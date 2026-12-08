use glow::{HasContext, PixelUnpackData};
use playback_core::{
    ColorMatrix, ColorRange, Error, PixelFormat, Renderer, Result, VideoData, VideoFormat,
    VideoFrame, VideoPlane,
};

use crate::{backend, egl::Surface};

const VERTEX: &str = r#"#version 300 es
out vec2 uv;

void main() {
    vec2 position = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(position * 2.0 - 1.0, 0.0, 1.0);
    uv = vec2(position.x, 1.0 - position.y);
}
"#;

const FRAGMENT: &str = r#"#version 300 es
precision highp float;
in vec2 uv;
out vec4 color;
uniform sampler2D plane0;
uniform sampler2D plane1;
uniform sampler2D plane2;
uniform int layout_id;
uniform vec3 yuv_offset;
uniform mat3 yuv_to_rgb;

void main() {
    ivec2 size = textureSize(plane0, 0);
    ivec2 pixel = clamp(ivec2(uv * vec2(size)), ivec2(0), size - 1);
    vec4 first = texelFetch(plane0, pixel, 0);
    if (layout_id == 0) {
        color = vec4(first.rgb, 1.0);
    } else if (layout_id == 1) {
        color = vec4(first.bgr, 1.0);
    } else {
        ivec2 chroma = pixel / 2;
        vec2 second = texelFetch(plane1, chroma, 0).rg;
        float v = layout_id == 2 ? second.g : texelFetch(plane2, chroma, 0).r;
        color = vec4(yuv_to_rgb * (vec3(first.r, second.r, v) - yuv_offset), 1.0);
    }
}
"#;

pub(super) struct Output {
    gl: glow::Context,
    // The context owns all GL objects and EGL destroys them with the context.
    surface: Surface,
    format: VideoFormat,
    planes: Vec<Plane>,
    packed: Vec<u8>,
    has_frame: bool,
}

struct Plane {
    texture: glow::Texture,
    format: u32,
    sample_bytes: usize,
}

const RED: (u32, u32, usize) = (glow::R8, glow::RED, 1);
const RG: (u32, u32, usize) = (glow::RG8, glow::RG, 2);
const RGBA: (u32, u32, usize) = (glow::RGBA8, glow::RGBA, 4);

impl Output {
    pub(super) fn new(width: u32, height: u32, title: &str, format: VideoFormat) -> Result<Self> {
        let surface = Surface::new(width, height, title)?;
        let (layout_id, layouts): (_, &[_]) = match format.pixel_format {
            PixelFormat::Rgba8 => (0, &[RGBA]),
            PixelFormat::Bgra8 => (1, &[RGBA]),
            PixelFormat::Nv12 => (2, &[RED, RG]),
            PixelFormat::Yuv420p => (3, &[RED, RED, RED]),
        };
        let (gl, planes) = {
            // SAFETY: Surface made its GLES 3 context current on this thread,
            // provides the matching GL ABI entry points, and owns the context
            // and libraries. All objects below belong to this context.
            unsafe {
                let gl = glow::Context::from_loader_function(|name| surface.load_proc(name));
                let limit = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) as u32;
                if format.width > limit || format.height > limit {
                    return Err(Error::Unsupported(format!(
                        "video dimensions exceed the GLES texture limit of {limit}"
                    )));
                }
                let program = program(&gl)?;
                let vao = gl
                    .create_vertex_array()
                    .map_err(|error| backend("create GLES vertex array", error))?;
                gl.bind_vertex_array(Some(vao));
                gl.use_program(Some(program));
                gl.uniform_1_i32(
                    gl.get_uniform_location(program, "layout_id").as_ref(),
                    layout_id,
                );
                let (offset, matrix) = color_conversion(format);
                gl.uniform_3_f32_slice(
                    gl.get_uniform_location(program, "yuv_offset").as_ref(),
                    &offset,
                );
                gl.uniform_matrix_3_f32_slice(
                    gl.get_uniform_location(program, "yuv_to_rgb").as_ref(),
                    false,
                    &matrix,
                );
                gl.clear_color(0.0, 0.0, 0.0, 1.0);
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);

                let mut planes = Vec::with_capacity(layouts.len());
                for (index, &(internal_format, format_token, sample_bytes)) in
                    layouts.iter().enumerate()
                {
                    let texture = gl
                        .create_texture()
                        .map_err(|error| backend("create GLES plane texture", error))?;
                    gl.active_texture(glow::TEXTURE0 + index as u32);
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_MIN_FILTER,
                        glow::NEAREST as i32,
                    );
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_MAG_FILTER,
                        glow::NEAREST as i32,
                    );
                    let (width, height) = if index == 0 {
                        (format.width, format.height)
                    } else {
                        (format.width.div_ceil(2), format.height.div_ceil(2))
                    };
                    gl.tex_storage_2d(
                        glow::TEXTURE_2D,
                        1,
                        internal_format,
                        width as i32,
                        height as i32,
                    );
                    gl.uniform_1_i32(
                        gl.get_uniform_location(program, &format!("plane{index}"))
                            .as_ref(),
                        index as i32,
                    );
                    planes.push(Plane {
                        texture,
                        format: format_token,
                        sample_bytes,
                    });
                }
                (gl, planes)
            }
        };
        let output = Self {
            gl,
            surface,
            format,
            planes,
            packed: Vec::new(),
            has_frame: false,
        };
        output.check_gl("initialize GLES drawing resources")?;
        Ok(output)
    }

    fn check_gl(&self, operation: &str) -> Result<()> {
        // SAFETY: Only called following GL work with this context current.
        let error = unsafe { self.gl.get_error() };
        if error != glow::NO_ERROR {
            return Err(backend(operation, format!("GL error {error:#06x}")));
        }
        Ok(())
    }

    fn upload(&mut self, input: &[VideoPlane]) -> Result<()> {
        self.surface.make_current()?;
        for (index, (input, plane)) in input.iter().zip(&self.planes).enumerate() {
            let row_bytes = input.width as usize * plane.sample_bytes;
            let bytes = if input.stride == row_bytes {
                &input.bytes
            } else {
                let length = row_bytes * input.height as usize;
                self.packed.clear();
                self.packed
                    .try_reserve(length)
                    .map_err(|error| backend("pack GLES plane rows", error))?;
                for row in 0..input.height as usize {
                    let start = row * input.stride;
                    self.packed
                        .extend_from_slice(&input.bytes[start..start + row_bytes]);
                }
                &self.packed
            };
            // SAFETY: The owned context and its matching texture are current.
            // Frame validation established the readable extents. The upload uses
            // tightly packed bytes and the context's one-byte unpack alignment.
            unsafe {
                self.gl.active_texture(glow::TEXTURE0 + index as u32);
                self.gl.bind_texture(glow::TEXTURE_2D, Some(plane.texture));
                self.gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    input.width as i32,
                    input.height as i32,
                    plane.format,
                    glow::UNSIGNED_BYTE,
                    PixelUnpackData::Slice(Some(bytes)),
                );
            }
        }
        self.check_gl("upload GLES video planes")?;
        self.has_frame = true;
        Ok(())
    }

    fn draw(&self) -> Result<()> {
        if !self.has_frame || !self.surface.window.visible {
            return Ok(());
        }
        self.surface.make_current()?;
        let (width, height) = self.surface.size()?;
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        let (video_width, video_height) = fitted_size(self.format, width, height);
        // SAFETY: The EGL surface and its owned context are current, and the
        // initialized program, vertex array, and textures remain bound.
        unsafe {
            if (video_width, video_height) != (width, height) {
                self.gl.clear(glow::COLOR_BUFFER_BIT);
            }
            self.gl.viewport(
                (width - video_width) / 2,
                (height - video_height) / 2,
                video_width,
                video_height,
            );
            self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
        self.check_gl("draw GLES video")?;
        self.surface.swap()
    }
}

impl Renderer for Output {
    fn present(&mut self, frame: &VideoFrame) -> Result<()> {
        if frame.format != self.format {
            return Err(Error::InvalidData("GLES video format changed".into()));
        }
        frame.validate()?;
        let VideoData::Cpu(planes) = &frame.data else {
            return Err(Error::Unsupported(
                "GLES requires CPU-visible video frames".into(),
            ));
        };
        self.upload(planes)?;
        self.draw()
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.surface.window.resize(width, height)?;
        self.draw()
    }

    fn flush(&mut self) -> Result<()> {
        self.has_frame = false;
        Ok(())
    }

    fn pump(&mut self) -> Result<()> {
        if self.surface.window.pump()? {
            self.draw()?;
        }
        Ok(())
    }
}

// The provided GL context must be current on this thread.
unsafe fn program(gl: &glow::Context) -> Result<glow::Program> {
    // SAFETY: The caller has made this GLES context current. All program and
    // shader uses below operate on handles created in this context.
    unsafe {
        let program = gl
            .create_program()
            .map_err(|error| backend("create GLES program", error))?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, VERTEX),
            (glow::FRAGMENT_SHADER, FRAGMENT),
        ] {
            let shader = gl
                .create_shader(kind)
                .map_err(|error| backend("create GLES shader", error))?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(backend(
                    "compile GLES shader",
                    gl.get_shader_info_log(shader),
                ));
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(backend(
                "link GLES program",
                gl.get_program_info_log(program),
            ));
        }
        Ok(program)
    }
}

fn fitted_size(format: VideoFormat, width: i32, height: i32) -> (i32, i32) {
    let source_width = i64::from(format.width);
    let source_height = i64::from(format.height);
    let scaled_width = i64::from(height) * source_width;
    let scaled_height = i64::from(width) * source_height;
    if scaled_width < scaled_height {
        ((scaled_width / source_height).max(1) as i32, height)
    } else {
        (width, (scaled_height / source_width).max(1) as i32)
    }
}

fn color_conversion(format: VideoFormat) -> ([f32; 3], [f32; 9]) {
    let (kr, kb) = match format.matrix {
        ColorMatrix::Bt601 => (0.299, 0.114),
        ColorMatrix::Bt709 => (0.2126, 0.0722),
        ColorMatrix::Bt2020 => (0.2627, 0.0593),
    };
    let kg = 1.0 - kr - kb;
    let (y_offset, y_scale, chroma_scale) = match format.range {
        ColorRange::Limited => (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0),
        ColorRange::Full => (0.0, 1.0, 1.0),
    };
    (
        [y_offset, 128.0 / 255.0, 128.0 / 255.0],
        [
            y_scale,
            y_scale,
            y_scale,
            0.0,
            -2.0 * kb * (1.0 - kb) / kg * chroma_scale,
            2.0 * (1.0 - kb) * chroma_scale,
            2.0 * (1.0 - kr) * chroma_scale,
            -2.0 * kr * (1.0 - kr) / kg * chroma_scale,
            0.0,
        ],
    )
}
