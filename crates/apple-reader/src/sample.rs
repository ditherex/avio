use std::{mem::size_of, ptr::NonNull, time::Duration};

use objc2_core_audio_types::{
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved,
    kAudioFormatLinearPCM,
};
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMTime, CMTimeFlags,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetDataSize, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferIsPlanar, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
    kCVReturnSuccess,
};
use playback_core::{
    AudioBlock, AudioFormat, ColorMatrix, ColorRange, Error, PixelFormat, Result, VideoData,
    VideoFormat, VideoFrame, VideoPlane,
};

const NANOS_PER_SECOND: i128 = 1_000_000_000;

pub(crate) fn media_nanoseconds(time: CMTime) -> Option<i128> {
    if time.timescale <= 0
        || time.epoch != 0
        || !time.flags.contains(CMTimeFlags::Valid)
        || time.flags.intersects(CMTimeFlags::ImpliedValueFlagsMask)
    {
        return None;
    }
    Some((i128::from(time.value) * NANOS_PER_SECOND).div_euclid(i128::from(time.timescale)))
}

fn timestamp(sample: &CMSampleBuffer) -> Result<i128> {
    // SAFETY: sample is live and presentation_time_stamp returns its time by value.
    media_nanoseconds(unsafe { sample.presentation_time_stamp() })
        .ok_or_else(|| Error::InvalidData("invalid AVFoundation sample timestamp".into()))
}

fn duration(nanos: i128) -> Result<Duration> {
    let seconds = u64::try_from(nanos.div_euclid(NANOS_PER_SECOND))
        .map_err(|_| Error::InvalidData("AVFoundation timestamp is out of range".into()))?;
    Ok(Duration::new(
        seconds,
        nanos.rem_euclid(NANOS_PER_SECOND) as u32,
    ))
}

pub(crate) fn decode_video(sample: &CMSampleBuffer, floor: i128) -> Result<Option<VideoFrame>> {
    let nanos = timestamp(sample)?;
    if nanos < floor {
        return Ok(None);
    }
    // SAFETY: The live video sample came from a reader output configured for BGRA pixel buffers.
    let buffer = unsafe { sample.image_buffer() }.ok_or_else(|| {
        Error::InvalidData("decoded AVFoundation video sample has no image".into())
    })?;
    if CVPixelBufferGetPixelFormatType(&buffer) != kCVPixelFormatType_32BGRA
        || CVPixelBufferIsPlanar(&buffer)
    {
        return Err(Error::Unsupported(
            "AVFoundation did not negotiate packed BGRA".into(),
        ));
    }
    let (width, height) = (
        CVPixelBufferGetWidth(&buffer),
        CVPixelBufferGetHeight(&buffer),
    );
    let row = width
        .checked_mul(4)
        .filter(|row| *row != 0)
        .ok_or_else(|| Error::InvalidData("invalid CoreVideo BGRA row width".into()))?;
    let stride = CVPixelBufferGetBytesPerRow(&buffer);
    let extent = height
        .checked_sub(1)
        .and_then(|last| last.checked_mul(stride))
        .and_then(|last| last.checked_add(row))
        .filter(|extent| *extent <= isize::MAX as usize)
        .ok_or_else(|| Error::InvalidData("invalid CoreVideo BGRA frame extent".into()))?;
    let geometry = |value| {
        u32::try_from(value)
            .map_err(|_| Error::InvalidData("CoreVideo dimensions exceed the frame limit".into()))
    };
    let format = VideoFormat {
        width: geometry(width)?,
        height: geometry(height)?,
        pixel_format: PixelFormat::Bgra8,
        matrix: ColorMatrix::Bt709,
        range: ColorRange::Full,
    };
    let lock = PixelLock::read(&buffer)?;
    let address = lock.address();
    if address.is_null() || stride < row || extent > CVPixelBufferGetDataSize(&buffer) {
        return Err(Error::InvalidData("truncated CoreVideo BGRA frame".into()));
    }
    let size = row
        .checked_mul(height)
        .ok_or_else(|| Error::InvalidData("CoreVideo BGRA size overflow".into()))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| Error::Backend("cannot allocate decoded BGRA frame".into()))?;
    for index in 0..height {
        // SAFETY: The read guard holds the live packed pixel buffer locked, and the checked
        // extent covers this row. Only initialized image bytes are borrowed, excluding padding.
        let source = unsafe { std::slice::from_raw_parts(address.add(index * stride), row) };
        bytes.extend_from_slice(source);
    }
    Ok(Some(VideoFrame {
        timestamp: duration(nanos)?,
        format,
        data: VideoData::Cpu(vec![VideoPlane {
            width: format.width,
            height: format.height,
            stride: row,
            bytes,
        }]),
    }))
}

struct PixelLock<'a>(&'a CVPixelBuffer);

impl<'a> PixelLock<'a> {
    fn read(buffer: &'a CVPixelBuffer) -> Result<Self> {
        // SAFETY: The live decoded pixel buffer is kept borrowed by this guard until unlock.
        let status =
            unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) };
        if status != kCVReturnSuccess {
            return Err(Error::Backend(format!(
                "lock CoreVideo BGRA buffer ({status})"
            )));
        }
        Ok(Self(buffer))
    }

    fn address(&self) -> *const u8 {
        CVPixelBufferGetBaseAddress(self.0).cast()
    }
}

impl Drop for PixelLock<'_> {
    fn drop(&mut self) {
        // SAFETY: PixelLock exists only after a successful read-only lock. No borrowed row escapes.
        let _ = unsafe { CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::ReadOnly) };
    }
}

pub(crate) fn decode_audio(sample: &CMSampleBuffer, floor: i128) -> Result<Option<AudioBlock>> {
    let nanos = timestamp(sample)?;
    // SAFETY: The sample is live and the format description, if present, is retained by the binding.
    let description = unsafe { sample.format_description() }.ok_or_else(|| {
        Error::InvalidData("AVFoundation audio sample has no format description".into())
    })?;
    // SAFETY: description is retained and comes from the decoded audio track. A non-null result
    // is borrowed from that format for the duration of this function.
    let stream =
        unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&description).as_ref() }
            .ok_or_else(|| {
                Error::InvalidData("AVFoundation audio sample has no stream description".into())
            })?;
    let sample_rate = stream.mSampleRate as u32;
    let channels = u16::try_from(stream.mChannelsPerFrame).map_err(|_| {
        Error::InvalidData("AVFoundation audio channel count exceeds frame limit".into())
    })?;
    if sample_rate == 0
        || f64::from(sample_rate) != stream.mSampleRate
        || channels == 0
        || stream.mFormatID != kAudioFormatLinearPCM
        || stream.mBitsPerChannel != 32
        || stream.mFormatFlags & kAudioFormatFlagIsFloat == 0
        || stream.mFormatFlags & (kAudioFormatFlagIsNonInterleaved | kAudioFormatFlagIsBigEndian)
            != 0
        || stream.mBytesPerFrame != 4 * u32::from(channels)
    {
        return Err(Error::Unsupported(
            "AVFoundation did not negotiate interleaved Float32 PCM".into(),
        ));
    }
    let format = AudioFormat {
        sample_rate,
        channels,
    };
    // SAFETY: The live sample supplies the per-channel frame count for its decoded PCM.
    let frames = usize::try_from(unsafe { sample.num_samples() })
        .map_err(|_| Error::InvalidData("invalid AVFoundation PCM frame count".into()))?;
    let rate = i128::from(format.sample_rate);
    let trim = ((floor - nanos).max(0) * rate + NANOS_PER_SECOND - 1) / NANOS_PER_SECOND;
    if trim >= frames as i128 {
        return Ok(None);
    }
    let channels = usize::from(channels);
    let byte_count = |frames: usize| {
        frames
            .checked_mul(channels * size_of::<f32>())
            .ok_or_else(|| Error::InvalidData("AVFoundation PCM byte count overflow".into()))
    };
    let trim = trim as usize;
    let offset = byte_count(trim)?;
    let length = byte_count(frames - trim)?;
    // SAFETY: sample is live and the block buffer, if present, is retained by the binding.
    let buffer = unsafe { sample.data_buffer() }
        .ok_or_else(|| Error::InvalidData("AVFoundation audio sample has no PCM data".into()))?;
    // SAFETY: buffer is live and reports its logical byte length, including noncontiguous storage.
    if unsafe { buffer.data_length() } != byte_count(frames)? {
        return Err(Error::InvalidData(
            "AVFoundation PCM length disagrees with frame count".into(),
        ));
    }
    let mut samples = Vec::new();
    let count = length / size_of::<f32>();
    samples
        .try_reserve_exact(count)
        .map_err(|_| Error::Backend("cannot allocate decoded PCM".into()))?;
    samples.resize(count, 0.0_f32);
    let destination = NonNull::from(&mut samples[..]).cast();
    // SAFETY: The owned output array provides exactly length writable bytes and every Float32
    // bit pattern is a valid Rust f32. The checked copy range lies within the live block buffer.
    let status = unsafe { buffer.copy_data_bytes(offset, length, destination) };
    if status != 0 {
        return Err(Error::Backend(format!(
            "copy AVFoundation PCM data ({status})"
        )));
    }
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err(Error::InvalidData(
            "AVFoundation decoded a non-finite audio sample".into(),
        ));
    }
    let timestamp = duration(nanos + (trim as i128 * NANOS_PER_SECOND) / rate)?;
    Ok(Some(AudioBlock {
        timestamp,
        format,
        samples,
    }))
}
