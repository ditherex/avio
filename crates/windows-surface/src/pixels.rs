#![forbid(unsafe_code)]

use playback_core::{ColorMatrix, ColorRange, Error, PixelFormat, Result, VideoData, VideoFrame};

// The maximum 2D texture dimension at D3D feature level 11_0.
const MAX_DIMENSION: u32 = 16_384;

/// Return whether both dimensions fit a feature-level 11_0 texture.
pub fn supported_size(width: u32, height: u32) -> bool {
    (1..=MAX_DIMENSION).contains(&width) && (1..=MAX_DIMENSION).contains(&height)
}

/// Allocate an opaque black BGRA8 image with tightly packed rows.
pub fn blank(width: u32, height: u32) -> Result<Vec<u8>> {
    if !supported_size(width, height) {
        return Err(Error::Unsupported(format!(
            "BGRA surface dimensions {width} × {height}"
        )));
    }
    let len = width as usize * height as usize * 4;
    let mut bgra = Vec::new();
    bgra.try_reserve_exact(len)
        .map_err(|error| Error::Backend(format!("allocate BGRA surface: {error}")))?;
    bgra.resize(len, 0);
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    Ok(bgra)
}

/// An owned CPU-converted BGRA8 image.
pub struct Image {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

impl Image {
    /// Validate CPU planes and convert their pixels to BGRA8.
    pub fn from_frame(frame: &VideoFrame) -> Result<Self> {
        let format = &frame.format;
        let (width, height) = (format.width, format.height);
        if !supported_size(width, height) {
            return Err(Error::Unsupported(format!(
                "BGRA conversion dimensions {width} × {height}"
            )));
        }
        frame.validate()?;
        let VideoData::Cpu(planes) = &frame.data else {
            return Err(Error::Unsupported(
                "BGRA conversion requires CPU video frames".into(),
            ));
        };
        let mut bgra = blank(width, height)?;
        let stride = width as usize * 4;
        match format.pixel_format {
            PixelFormat::Bgra8 | PixelFormat::Rgba8 => {
                for (row, output) in bgra.chunks_exact_mut(stride).enumerate() {
                    let offset = row * planes[0].stride;
                    output.copy_from_slice(&planes[0].bytes[offset..offset + stride]);
                    if format.pixel_format == PixelFormat::Rgba8 {
                        for pixel in output.as_chunks_mut::<4>().0 {
                            pixel.swap(0, 2);
                        }
                    }
                }
            }
            PixelFormat::Yuv420p | PixelFormat::Nv12 => {
                let conversion = YuvConversion::new(format.matrix, format.range);
                for (row, output) in bgra.chunks_exact_mut(stride).enumerate() {
                    let luma_offset = row * planes[0].stride;
                    let cb_offset = (row / 2) * planes[1].stride;
                    for (column, pixel) in output.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (cb, cr) = if format.pixel_format == PixelFormat::Yuv420p {
                            let cr_offset = (row / 2) * planes[2].stride;
                            (
                                planes[1].bytes[cb_offset + column / 2],
                                planes[2].bytes[cr_offset + column / 2],
                            )
                        } else {
                            let offset = cb_offset + (column / 2) * 2;
                            (planes[1].bytes[offset], planes[1].bytes[offset + 1])
                        };
                        *pixel = conversion.bgra(planes[0].bytes[luma_offset + column], cb, cr);
                    }
                }
            }
        }
        Ok(Self {
            width,
            height,
            bgra,
        })
    }

    /// Scale to fit the target, preserving aspect ratio against opaque black.
    pub fn fit(&self, width: u32, height: u32) -> Result<std::borrow::Cow<'_, [u8]>> {
        if (width, height) == (self.width, self.height) {
            return Ok(std::borrow::Cow::Borrowed(&self.bgra));
        }

        let mut bgra = blank(width, height)?;
        let (left, top, fit_width, fit_height) = fit((self.width, self.height), (width, height));
        for row in 0..fit_height {
            let source_row = row * self.height / fit_height;
            let output_row = (row + top) * width + left;
            for column in 0..fit_width {
                let source_column = column * self.width / fit_width;
                let source = ((source_row * self.width + source_column) * 4) as usize;
                let output = ((output_row + column) * 4) as usize;
                bgra[output..output + 4].copy_from_slice(&self.bgra[source..source + 4]);
            }
        }
        Ok(std::borrow::Cow::Owned(bgra))
    }
}

/// Fit a source inside an output rectangle, returning left, top, width, height.
/// Both source and output must have dimensions accepted by [`supported_size`].
pub fn fit(source: (u32, u32), output: (u32, u32)) -> (u32, u32, u32, u32) {
    // Both extents are bounded by the FL11_0 limit, so the products fit u32.
    let (source_width, source_height) = source;
    let (width, height) = output;
    let fit_width = width.min((height * source_width / source_height).max(1));
    let fit_height = height.min((width * source_height / source_width).max(1));
    (
        (width - fit_width) / 2,
        (height - fit_height) / 2,
        fit_width,
        fit_height,
    )
}

struct YuvConversion {
    y_offset: f32,
    y_scale: f32,
    c_scale: f32,
    red_cr: f32,
    green_cb: f32,
    green_cr: f32,
    blue_cb: f32,
}

impl YuvConversion {
    fn new(matrix: ColorMatrix, range: ColorRange) -> Self {
        // Coefficients for gamma-encoded RGB derived from the corresponding
        // luma weights. BT.2020 here uses non-constant luminance SDR Y′CbCr.
        let (kr, kb) = match matrix {
            ColorMatrix::Bt601 => (0.299, 0.114),
            ColorMatrix::Bt709 => (0.2126, 0.0722),
            ColorMatrix::Bt2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let (y_offset, y_scale, c_scale) = match range {
            ColorRange::Limited => (16.0, 255.0 / 219.0, 255.0 / 224.0),
            ColorRange::Full => (0.0, 1.0, 1.0),
        };
        let red_cr = 2.0 * (1.0 - kr);
        let blue_cb = 2.0 * (1.0 - kb);
        Self {
            y_offset,
            y_scale,
            c_scale,
            red_cr,
            green_cb: kb * blue_cb / kg,
            green_cr: kr * red_cr / kg,
            blue_cb,
        }
    }

    fn bgra(&self, y: u8, cb: u8, cr: u8) -> [u8; 4] {
        let y = (f32::from(y) - self.y_offset) * self.y_scale;
        let cb = (f32::from(cb) - 128.0) * self.c_scale;
        let cr = (f32::from(cr) - 128.0) * self.c_scale;
        let byte = |channel: f32| channel.round().clamp(0.0, 255.0) as u8;
        [
            byte(y + self.blue_cb * cb),
            byte(y - self.green_cb * cb - self.green_cr * cr),
            byte(y + self.red_cr * cr),
            255,
        ]
    }
}
