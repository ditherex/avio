use playback_core::{ColorMatrix, ColorRange, Error, PixelFormat, Result, VideoData, VideoFrame};

const MAX_EDGE: u32 = 8192;
const MAX_PIXELS: u32 = 8192 * 4320;

#[derive(Clone, Copy)]
pub(super) struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        if !(1..=MAX_EDGE).contains(&width)
            || !(1..=MAX_EDGE).contains(&height)
            || width * height > MAX_PIXELS
        {
            return Err(Error::Unsupported(format!(
                "software video dimensions {width} × {height}"
            )));
        }
        Ok(Self { width, height })
    }

    pub fn fit(self, source: Self) -> Area {
        let width_constrained = self.width * source.height <= self.height * source.width;
        let size = if width_constrained {
            Self {
                width: self.width,
                height: (source.height * self.width / source.width).max(1),
            }
        } else {
            Self {
                width: (source.width * self.height / source.height).max(1),
                height: self.height,
            }
        };
        Area {
            size,
            x: (self.width - size.width) / 2,
            y: (self.height - size.height) / 2,
        }
    }
}

pub(super) struct Area {
    pub size: Size,
    pub x: u32,
    pub y: u32,
}

#[derive(Default)]
pub(super) struct Image {
    pub size: Option<Size>,
    pub pixels: Vec<[u8; 4]>,
}

impl Image {
    pub fn update(&mut self, frame: &VideoFrame) -> Result<()> {
        frame.validate()?;
        let size = Size::new(frame.format.width, frame.format.height)?;
        let VideoData::Cpu(planes) = &frame.data else {
            return Err(Error::Unsupported(
                "software video requires CPU-visible frames".into(),
            ));
        };
        let width = size.width as usize;
        let length = width * size.height as usize;
        self.pixels
            .try_reserve_exact(length.saturating_sub(self.pixels.len()))
            .map_err(|error| Error::Backend(format!("allocate software video frame: {error}")))?;
        self.pixels.resize(length, [0; 4]);
        let packed = match frame.format.pixel_format {
            PixelFormat::Rgba8 => Some((2, 1, 0)),
            PixelFormat::Bgra8 => Some((0, 1, 2)),
            PixelFormat::Yuv420p | PixelFormat::Nv12 => None,
        };

        if let Some((b, g, r)) = packed {
            for (y, destination) in self.pixels.chunks_exact_mut(width).enumerate() {
                let start = y * planes[0].stride;
                let input = &planes[0].bytes[start..start + width * 4];
                for (destination, source) in destination.iter_mut().zip(input.as_chunks::<4>().0) {
                    *destination = [source[b], source[g], source[r], 0];
                }
            }
        } else {
            let conversion = Yuv::new(frame.format.matrix, frame.format.range);
            for (y, destination) in self.pixels.chunks_exact_mut(width).enumerate() {
                let luma = y * planes[0].stride;
                let chroma = y / 2 * planes[1].stride;
                for (x, pixel) in destination.iter_mut().enumerate() {
                    let y_value = planes[0].bytes[luma + x];
                    let (u, v) = if frame.format.pixel_format == PixelFormat::Nv12 {
                        let offset = chroma + x / 2 * 2;
                        (planes[1].bytes[offset], planes[1].bytes[offset + 1])
                    } else {
                        let v_offset = y / 2 * planes[2].stride + x / 2;
                        (planes[1].bytes[chroma + x / 2], planes[2].bytes[v_offset])
                    };
                    *pixel = conversion.bgr(y_value, u, v);
                }
            }
        }
        self.size = Some(size);
        Ok(())
    }

    pub fn clear(&mut self) {
        self.size = None;
        self.pixels.clear();
    }
}

struct Yuv {
    y_offset: f32,
    y_scale: f32,
    blue: f32,
    red: f32,
    green_u: f32,
    green_v: f32,
}

impl Yuv {
    fn new(matrix: ColorMatrix, range: ColorRange) -> Self {
        let (kr, kb) = match matrix {
            ColorMatrix::Bt601 => (0.299, 0.114),
            ColorMatrix::Bt709 => (0.2126, 0.0722),
            ColorMatrix::Bt2020 => (0.2627, 0.0593),
        };
        let (y_offset, y_scale, chroma_scale) = match range {
            ColorRange::Limited => (16.0, 255.0 / 219.0, 255.0 / 224.0),
            ColorRange::Full => (0.0, 1.0, 1.0),
        };
        let blue = 2.0 * (1.0 - kb) * chroma_scale;
        let red = 2.0 * (1.0 - kr) * chroma_scale;
        let kg = 1.0 - kr - kb;
        Self {
            y_offset,
            y_scale,
            blue,
            red,
            green_u: blue * kb / kg,
            green_v: red * kr / kg,
        }
    }

    fn bgr(&self, y: u8, u: u8, v: u8) -> [u8; 4] {
        let y = (f32::from(y) - self.y_offset) * self.y_scale;
        let u = f32::from(u) - 128.0;
        let v = f32::from(v) - 128.0;
        [
            (y + self.blue * u).round() as u8,
            (y - self.green_u * u - self.green_v * v).round() as u8,
            (y + self.red * v).round() as u8,
            0,
        ]
    }
}
