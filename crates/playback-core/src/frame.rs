use crate::{Error, Result};
use std::{any::Any, fmt::Debug, sync::Arc, time::Duration};

/// A decoded audio stream's interleaved sample layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioFormat {
    /// Samples per second per channel.
    pub sample_rate: u32,
    /// Interleaved channels per sample frame.
    pub channels: u16,
}

impl AudioFormat {
    /// Returns the duration of the given number of sample frames.
    pub fn duration(self, frames: u64) -> Duration {
        let rate = u64::from(self.sample_rate.max(1));
        let nanos = (frames % rate) * 1_000_000_000 / rate;
        Duration::new(frames / rate, nanos as u32)
    }

    pub(crate) fn validate(self) -> Result<()> {
        if self.sample_rate == 0 || self.channels == 0 {
            return Err(Error::InvalidData(
                "zero audio rate or channel count".into(),
            ));
        }
        Ok(())
    }
}

/// Owned interleaved PCM samples, with nominal range `[-1.0, 1.0]`.
#[derive(Clone, Debug)]
pub struct AudioBlock {
    /// Presentation timestamp of the first complete sample frame.
    pub timestamp: Duration,
    /// Format of the samples in this block.
    pub format: AudioFormat,
    /// Interleaved floating-point samples.
    pub samples: Vec<f32>,
}

impl AudioBlock {
    /// Returns the number of complete sample frames.
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.format.channels.max(1))
    }

    /// Validates the format and the complete interleaved sample layout.
    pub fn validate(&self) -> Result<()> {
        self.format.validate()?;
        if !self
            .samples
            .len()
            .is_multiple_of(usize::from(self.format.channels))
        {
            return Err(Error::InvalidData("incomplete audio sample frame".into()));
        }
        Ok(())
    }
}

/// The decoded video pixel layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PixelFormat {
    /// Three eight-bit planes in Y, U, V order with 4:2:0 chroma.
    Yuv420p,
    /// An eight-bit Y plane and an interleaved UV plane with 4:2:0 chroma.
    Nv12,
    /// Packed eight-bit RGBA.
    Rgba8,
    /// Packed eight-bit BGRA.
    Bgra8,
}

/// The matrix used to convert YUV to RGB.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorMatrix {
    /// ITU-R BT.601.
    Bt601,
    /// ITU-R BT.709.
    Bt709,
    /// ITU-R BT.2020 non-constant luminance.
    Bt2020,
}

/// The quantization range of the stored component values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorRange {
    /// Video range, with eight-bit luma endpoints 16 and 235.
    Limited,
    /// Full range, with eight-bit luma endpoints 0 and 255.
    Full,
}

/// The decoded video stream layout and color description.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoFormat {
    /// Full image width in pixels.
    pub width: u32,
    /// Full image height in pixels.
    pub height: u32,
    /// Layout of decoded pixels.
    pub pixel_format: PixelFormat,
    /// YUV conversion matrix.
    pub matrix: ColorMatrix,
    /// Component quantization range.
    pub range: ColorRange,
}

impl VideoFormat {
    pub(crate) fn validate(self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            return Err(Error::InvalidData("zero video width or height".into()));
        }
        Ok(())
    }
}

/// A CPU image plane with explicit row stride and sample dimensions.
#[derive(Clone, Debug)]
pub struct VideoPlane {
    /// Plane width in samples. For NV12 UV, one sample is a UV pair.
    pub width: u32,
    /// Plane height in rows.
    pub height: u32,
    /// Row stride in bytes, including padding.
    pub stride: usize,
    /// Bytes starting at the top-left sample.
    pub bytes: Vec<u8>,
}

/// A frame resource owned by a GPU adapter.
///
/// Adapters use the identity to check device compatibility. Device-specific
/// synchronization, handles and resource release stay with the concrete adapter.
pub trait GpuResource: Any + Debug + Send + Sync {
    /// Returns the owning adapter's device identity.
    fn device_id(&self) -> &str;
    /// Returns the concrete resource for an adapter-specific downcast.
    fn as_any(&self) -> &dyn Any;
}

/// The pixel storage owned by a video frame.
#[derive(Clone, Debug)]
pub enum VideoData {
    /// CPU-visible planes in pixel format order.
    Cpu(Vec<VideoPlane>),
    /// An adapter-owned, reference-counted GPU resource.
    Gpu(Arc<dyn GpuResource>),
}

/// A decoded video picture with its presentation timestamp.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    /// Presentation timestamp on the media timeline.
    pub timestamp: Duration,
    /// Format of this frame.
    pub format: VideoFormat,
    /// Owned CPU planes or a GPU resource.
    pub data: VideoData,
}

impl VideoFrame {
    /// Validates dimensions and the readable extent of any CPU planes.
    pub fn validate(&self) -> Result<()> {
        self.format.validate()?;
        let VideoData::Cpu(planes) = &self.data else {
            return Ok(());
        };
        let VideoFormat {
            width,
            height,
            pixel_format,
            ..
        } = self.format;
        let chroma_width = width.div_ceil(2);
        let chroma_height = height.div_ceil(2);
        let luma = (width, height, 1);
        let planar_chroma = (chroma_width, chroma_height, 1);
        let expected: &[_] = match pixel_format {
            PixelFormat::Yuv420p => &[luma, planar_chroma, planar_chroma],
            PixelFormat::Nv12 => &[luma, (chroma_width, chroma_height, 2)],
            PixelFormat::Rgba8 | PixelFormat::Bgra8 => &[(width, height, 4)],
        };
        if planes.len() != expected.len() {
            return Err(Error::InvalidData(
                "incorrect number of video planes".into(),
            ));
        }
        for (plane, &(width, height, sample_bytes)) in planes.iter().zip(expected) {
            let row = (width as usize).checked_mul(sample_bytes);
            let extent = (height as usize - 1)
                .checked_mul(plane.stride)
                .and_then(|offset| row.and_then(|row| offset.checked_add(row)));
            if plane.width != width
                || plane.height != height
                || row.is_none_or(|row| plane.stride < row)
                || extent.is_none_or(|extent| plane.bytes.len() < extent)
            {
                return Err(Error::InvalidData("invalid video plane layout".into()));
            }
        }
        Ok(())
    }
}

/// One piece of decoded media in presentation order within its track.
#[derive(Clone, Debug)]
pub enum MediaFrame {
    /// A block of interleaved audio samples.
    Audio(AudioBlock),
    /// A decoded video picture.
    Video(VideoFrame),
}

/// Decoded format of a track.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrackFormat {
    /// Interleaved PCM.
    Audio(AudioFormat),
    /// Decoded video.
    Video(VideoFormat),
}

/// Description of the tracks selected for playback.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MediaInfo {
    /// Decoded video format, when present.
    pub video: Option<VideoFormat>,
    /// Decoded audio format, when present.
    pub audio: Option<AudioFormat>,
    /// Duration of the complete presentation, when available.
    pub duration: Option<Duration>,
}

impl MediaInfo {
    pub(crate) fn validate(self) -> Result<()> {
        if let Some(audio) = self.audio {
            audio.validate()?;
        }
        if let Some(video) = self.video {
            video.validate()?;
        }
        if self.audio.is_none() && self.video.is_none() {
            return Err(Error::Unsupported("no playable tracks".into()));
        }
        Ok(())
    }
}
