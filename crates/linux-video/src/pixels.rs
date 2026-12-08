#![forbid(unsafe_code)]

use playback_core::{ColorMatrix, ColorRange, Error, PixelFormat, Result, VideoData, VideoFrame};

pub(crate) fn convert(frame: &VideoFrame, target: &mut Vec<u8>) -> Result<()> {
    frame.validate()?;
    let VideoData::Cpu(planes) = &frame.data else {
        return Err(Error::Unsupported(
            "Linux Vulkan requires CPU-visible video frames".into(),
        ));
    };
    let width = frame.format.width as usize;
    let height = frame.format.height as usize;
    let length = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| Error::InvalidData("video frame byte count overflow".into()))?;
    if length > target.capacity() {
        target
            .try_reserve_exact(length - target.len())
            .map_err(|error| Error::Backend(format!("allocate video frame buffer: {error}")))?;
    }
    target.resize(length, 255);
    match frame.format.pixel_format {
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => {
            let swap = frame.format.pixel_format == PixelFormat::Bgra8;
            let plane = &planes[0];
            for (row, output) in target.chunks_exact_mut(width * 4).enumerate() {
                let input = &plane.bytes[row * plane.stride..][..width * 4];
                for (src, dst) in input
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(output.as_chunks_mut::<4>().0)
                {
                    let rgba = if swap {
                        [src[2], src[1], src[0], 255]
                    } else {
                        [src[0], src[1], src[2], 255]
                    };
                    *dst = rgba;
                }
            }
        }
        PixelFormat::Yuv420p | PixelFormat::Nv12 => {
            let conversion = Yuv::new(frame.format.matrix, frame.format.range);
            let planar = frame.format.pixel_format == PixelFormat::Yuv420p;
            for (row, output) in target.chunks_exact_mut(width * 4).enumerate() {
                let luma = &planes[0].bytes[row * planes[0].stride..];
                let chroma = &planes[1].bytes[(row / 2) * planes[1].stride..];
                let v = planar.then(|| &planes[2].bytes[(row / 2) * planes[2].stride..]);
                for (column, dst) in output.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let chroma_column = column / 2;
                    let (u, v) = match v {
                        Some(v) => (chroma[chroma_column], v[chroma_column]),
                        None => (chroma[chroma_column * 2], chroma[chroma_column * 2 + 1]),
                    };
                    *dst = conversion.rgba(luma[column], u, v);
                }
            }
        }
    }
    Ok(())
}

struct Yuv {
    y_offset: f32,
    y_scale: f32,
    chroma_scale: f32,
    red: f32,
    green_u: f32,
    green_v: f32,
    blue: f32,
}

impl Yuv {
    fn new(matrix: ColorMatrix, range: ColorRange) -> Self {
        let (kr, kb) = match matrix {
            ColorMatrix::Bt601 => (0.299, 0.114),
            ColorMatrix::Bt709 => (0.2126, 0.0722),
            ColorMatrix::Bt2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let (y_offset, y_scale, chroma_scale) = match range {
            ColorRange::Limited => (16.0, 255.0 / 219.0, 255.0 / 224.0),
            ColorRange::Full => (0.0, 1.0, 1.0),
        };
        Self {
            y_offset,
            y_scale,
            chroma_scale,
            red: 2.0 * (1.0 - kr),
            green_u: -2.0 * kb * (1.0 - kb) / kg,
            green_v: -2.0 * kr * (1.0 - kr) / kg,
            blue: 2.0 * (1.0 - kb),
        }
    }

    fn rgba(&self, y: u8, u: u8, v: u8) -> [u8; 4] {
        let y = (f32::from(y) - self.y_offset) * self.y_scale;
        let u = (f32::from(u) - 128.0) * self.chroma_scale;
        let v = (f32::from(v) - 128.0) * self.chroma_scale;
        let quantize = |x: f32| x.round().clamp(0.0, 255.0) as u8;
        [
            quantize(y + self.red * v),
            quantize(y + self.green_u * u + self.green_v * v),
            quantize(y + self.blue * u),
            255,
        ]
    }
}
