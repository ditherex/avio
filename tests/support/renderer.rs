//! Shared public-API contract exercised by each native renderer adapter.

use std::{any::Any, sync::Arc, time::Duration};

use playback_core::{
    ColorMatrix, ColorRange, Error, GpuResource, PixelFormat, RendererFactory, VideoData,
    VideoFormat, VideoFrame, VideoPlane,
};

pub const PIXEL_FORMATS: [PixelFormat; 4] = [
    PixelFormat::Rgba8,
    PixelFormat::Bgra8,
    PixelFormat::Nv12,
    PixelFormat::Yuv420p,
];

pub fn format(pixel_format: PixelFormat, width: u32, height: u32) -> VideoFormat {
    VideoFormat {
        width,
        height,
        pixel_format,
        matrix: ColorMatrix::Bt709,
        range: ColorRange::Limited,
    }
}

pub fn factory_contract(factory: &dyn RendererFactory, id: &str) {
    assert_eq!(factory.id(), id);
    assert!(factory.decode_device().unwrap().is_none());
    assert!(matches!(
        factory.create_with_decode_device(&format(PixelFormat::Rgba8, 5, 3), &()),
        Err(Error::Unsupported(_))
    ));
    for pixel_format in PIXEL_FORMATS {
        assert!(factory.supports(&format(pixel_format, 5, 3)));
        for (width, height) in [(0, 3), (5, 0), (0, 0)] {
            let invalid = format(pixel_format, width, height);
            assert!(!factory.supports(&invalid));
            assert!(matches!(
                factory.create(&invalid),
                Err(Error::Unsupported(_))
            ));
        }
    }
}

// Original, generated in memory: no binary fixture or external provenance.
// Each last row omits trailing padding, which is legal in the public frame API.
fn frame(format: VideoFormat) -> VideoFrame {
    let plane = |width: u32, height: u32, sample_bytes: usize, value: u8| {
        let row = width as usize * sample_bytes;
        let stride = row + 7;
        VideoPlane {
            width,
            height,
            stride,
            bytes: vec![value; stride * (height as usize - 1) + row],
        }
    };
    let (width, height) = (format.width, format.height);
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let planes = match format.pixel_format {
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => vec![plane(width, height, 4, 180)],
        PixelFormat::Nv12 => vec![plane(width, height, 1, 90), plane(cw, ch, 2, 128)],
        PixelFormat::Yuv420p => vec![
            plane(width, height, 1, 90),
            plane(cw, ch, 1, 128),
            plane(cw, ch, 1, 128),
        ],
    };
    VideoFrame {
        timestamp: Duration::ZERO,
        format,
        data: VideoData::Cpu(planes),
    }
}

#[derive(Debug)]
struct ForeignResource;

impl GpuResource for ForeignResource {
    fn device_id(&self) -> &str {
        "foreign-test-device"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Requires a real display/adapter. Errors fail rather than masquerade as skips.
pub fn lifecycle(factory: &dyn RendererFactory) {
    for pixel_format in PIXEL_FORMATS {
        for matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709, ColorMatrix::Bt2020] {
            for range in [ColorRange::Limited, ColorRange::Full] {
                let format = VideoFormat {
                    matrix,
                    range,
                    ..format(pixel_format, 5, 3)
                };
                let mut renderer = factory.create(&format).expect("create native renderer");
                renderer.pump().expect("pump before first frame");
                renderer.flush().expect("flush before first frame");
                let valid = frame(format);
                valid.validate().expect("generated public frame is valid");
                renderer
                    .present(&valid)
                    .expect("present padded odd-sized frame");
                renderer.resize(96, 96).expect("resize to square");
                renderer.pump().expect("redraw after resize");
                renderer.present(&valid).expect("present after resize");

                for damage in 0..5 {
                    let mut invalid = valid.clone();
                    let VideoData::Cpu(planes) = &mut invalid.data else {
                        unreachable!();
                    };
                    match damage {
                        0 => planes.clear(),
                        1 => planes[0].stride = 0,
                        2 => {
                            planes[0].bytes.pop();
                        }
                        3 => planes[0].width += 1,
                        _ => planes[0].stride = usize::MAX,
                    }
                    assert!(matches!(
                        renderer.present(&invalid),
                        Err(Error::InvalidData(_))
                    ));
                }
                let gpu = VideoFrame {
                    data: VideoData::Gpu(Arc::new(ForeignResource)),
                    ..valid.clone()
                };
                assert!(matches!(renderer.present(&gpu), Err(Error::Unsupported(_))));
                // Failed input must not poison subsequent valid presentation.
                renderer
                    .present(&valid)
                    .expect("recover after invalid input");
                renderer.flush().expect("flush submitted frame");
                renderer.pump().expect("pump after flush");
                renderer.resize(120, 72).expect("resize after flush");
                renderer.present(&valid).expect("present after flush");
            }
        }
    }
}
