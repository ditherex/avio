use std::{marker::PhantomData, os::windows::ffi::OsStrExt, path::Path, rc::Rc, time::Duration};

use playback_core::{
    AudioBlock, AudioFormat, ColorMatrix, ColorRange, Error, MediaFrame, MediaInfo, PixelFormat,
    Reader, ReaderCapability, ReaderFactory, Result, VideoData, VideoFormat, VideoFrame,
    VideoPlane,
};
use windows::Win32::Media::MediaFoundation::{
    MFNominalRange_0_255 as FULL_RANGE, MFNominalRange_16_235 as LIMITED_RANGE,
    MFVideoTransferMatrix_BT601 as BT601, MFVideoTransferMatrix_BT709 as BT709,
    MFVideoTransferMatrix_BT2020_10 as BT2020_10, MFVideoTransferMatrix_BT2020_12 as BT2020_12,
};
use windows::{
    Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        Media::MediaFoundation::*,
        System::Com::{
            COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT,
        },
    },
    core::{GUID, Interface, PCWSTR},
};

const TICKS_PER_SECOND: u128 = 10_000_000;
const CAPABILITIES: &[ReaderCapability] = &[ReaderCapability {
    extensions: &["mp4"],
    video: &[PixelFormat::Nv12],
    audio: true,
}];

/// Opens the first supported H.264 video and AAC audio tracks in a local MP4 file.
/// Video is returned as CPU NV12. Audio is returned as interleaved normalized f32.
#[derive(Clone, Copy, Debug, Default)]
pub struct MediaFoundationReaderFactory;

impl ReaderFactory for MediaFoundationReaderFactory {
    fn id(&self) -> &str {
        "media-foundation"
    }

    fn capabilities(&self) -> &[ReaderCapability] {
        CAPABILITIES
    }

    fn open(&self, path: &Path) -> Result<Box<dyn Reader>> {
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
        {
            return Err(Error::Unsupported(
                "Media Foundation reader expects an MP4 path".into(),
            ));
        }
        if !std::fs::metadata(path).map_err(Error::Io)?.is_file() {
            return Err(Error::Unsupported(
                "Media Foundation reader expects a regular file".into(),
            ));
        }
        Ok(Box::new(FoundationReader::open(
            &std::path::absolute(path).map_err(Error::Io)?,
        )?))
    }
}

struct ComApartment {
    initialized_here: bool,
    _thread_affine: PhantomData<Rc<()>>,
}

impl ComApartment {
    fn enter() -> Result<Self> {
        // SAFETY: Initialize COM on this thread using the required null reserved pointer.
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let initialized_here = status != RPC_E_CHANGED_MODE;
        if initialized_here {
            status.ok().map_err(backend("CoInitializeEx"))?;
        }
        Ok(Self {
            initialized_here,
            _thread_affine: PhantomData,
        })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.initialized_here {
            // SAFETY: This balances one successful initialization on the same thread.
            // The Rc marker prevents moving the guard to a different thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct Foundation;

impl Foundation {
    fn start() -> Result<Self> {
        // SAFETY: The caller has entered COM; this is a host thread and needs local I/O only.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(backend("MFStartup"))?;
        Ok(Self)
    }
}

impl Drop for Foundation {
    fn drop(&mut self) {
        // SAFETY: This balances successful MFStartup after the Source Reader was released.
        let _ = unsafe { MFShutdown() };
    }
}

struct Track<T> {
    index: u32,
    format: T,
    ended: bool,
}

struct VideoLayout {
    format: VideoFormat,
    stride: usize,
}

struct FoundationReader {
    reader: IMFSourceReader,
    video: Option<Track<VideoLayout>>,
    audio: Option<Track<AudioFormat>>,
    info: MediaInfo,
    seek_floor: i64,
    _foundation: Foundation,
    _apartment: ComApartment,
}

impl FoundationReader {
    fn open(path: &Path) -> Result<Self> {
        let apartment = ComApartment::enter()?;
        let foundation = Foundation::start()?;
        let mut filename: Vec<u16> = path.as_os_str().encode_wide().collect();
        filename.push(0);
        // SAFETY: filename owns a terminated wide path for the duration of this synchronous
        // call. Default source reader attributes leave async callbacks and D3D surfaces disabled.
        let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(filename.as_ptr()), None) }
            .map_err(backend("open Media Foundation source"))?;
        // SAFETY: The reader is initialized and this is the documented all-streams selector.
        unsafe { reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false) }
            .map_err(backend("deselect source streams"))?;
        let mut video = None;
        let mut audio = None;
        for index in 0..u32::MAX {
            // SAFETY: The call owns its returned COM pointer and reports out-of-range indexes.
            let native = match unsafe { reader.GetNativeMediaType(index, 0) } {
                Ok(media_type) => media_type,
                Err(error) if error.code() == MF_E_INVALIDSTREAMNUMBER => break,
                Err(error) if error.code() == MF_E_NO_MORE_TYPES => continue,
                Err(error) => return Err(backend("get native media type")(error)),
            };
            // SAFETY: native is an initialized media type and MF_MT_SUBTYPE is a GUID key.
            let subtype =
                unsafe { native.GetGUID(&MF_MT_SUBTYPE) }.map_err(backend("get native subtype"))?;
            if subtype == MFVideoFormat_H264 && video.is_none() {
                let decoded = negotiate(
                    &reader,
                    index,
                    &MFMediaType_Video,
                    &MFVideoFormat_NV12,
                    false,
                )?;
                video = Some(Track {
                    index,
                    format: video_layout(&decoded, &native)?,
                    ended: false,
                });
            } else if subtype == MFAudioFormat_AAC && audio.is_none() {
                let decoded =
                    negotiate(&reader, index, &MFMediaType_Audio, &MFAudioFormat_PCM, true)?;
                audio = Some(Track {
                    index,
                    format: audio_format(&decoded)?,
                    ended: false,
                });
            }
        }
        if video.is_none() && audio.is_none() {
            return Err(Error::Unsupported(
                "MP4 has no supported H.264 or AAC track".into(),
            ));
        }
        // SAFETY: The media-source selector and duration key request an owned PROPVARIANT.
        let duration = unsafe {
            reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        }
        .ok()
        .and_then(|value| u64::try_from(&value).ok())
        .map(ticks_to_duration);
        let info = MediaInfo {
            video: video.as_ref().map(|track| track.format.format),
            audio: audio.as_ref().map(|track| track.format),
            duration,
        };
        Ok(Self {
            reader,
            video,
            audio,
            info,
            seek_floor: 0,
            _foundation: foundation,
            _apartment: apartment,
        })
    }
}

impl Reader for FoundationReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next(&mut self) -> Result<Option<MediaFrame>> {
        while self.video.as_ref().is_some_and(|track| !track.ended)
            || self.audio.as_ref().is_some_and(|track| !track.ended)
        {
            let (mut index, mut flags, mut timestamp) = (0, 0, 0);
            let mut sample = None;
            // SAFETY: A synchronous reader accepts initialized writable out slots for all
            // four values. The returned sample, if present, is an owned COM reference.
            let read = unsafe {
                self.reader.ReadSample(
                    MF_SOURCE_READER_ANY_STREAM.0 as u32,
                    0,
                    Some(&mut index),
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )
            };
            match read {
                Ok(()) => {}
                Err(error) if error.code() == MF_E_END_OF_STREAM => break,
                Err(error) => return Err(backend("read decoded sample")(error)),
            }
            let flags = MF_SOURCE_READER_FLAG(flags as i32);
            if flags.contains(MF_SOURCE_READERF_ERROR) {
                return Err(Error::Backend(
                    "Media Foundation reported a stream error".into(),
                ));
            }
            let ended = flags.contains(MF_SOURCE_READERF_ENDOFSTREAM);
            let changed = flags.contains(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED)
                || flags.contains(MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED);
            if let Some(track) = self.video.as_mut().filter(|track| track.index == index) {
                track.ended |= ended;
                if changed {
                    // SAFETY: The index identifies the selected video stream and both results own COM references.
                    let (decoded, native) = unsafe {
                        (
                            self.reader.GetCurrentMediaType(index),
                            self.reader.GetNativeMediaType(
                                index,
                                MF_SOURCE_READER_CURRENT_TYPE_INDEX.0 as u32,
                            ),
                        )
                    };
                    let decoded = decoded.map_err(backend("get changed video type"))?;
                    let native = native.map_err(backend("get changed native video type"))?;
                    let layout = video_layout(&decoded, &native)?;
                    if layout.format != track.format.format {
                        return Err(Error::Unsupported(
                            "video format changed during playback".into(),
                        ));
                    }
                    track.format = layout;
                }
                if let Some(sample) = sample.filter(|_| timestamp >= self.seek_floor) {
                    return decode_video(&track.format, sample, timestamp as u64).map(Some);
                }
            } else if let Some(track) = self.audio.as_mut().filter(|track| track.index == index) {
                track.ended |= ended;
                if changed {
                    // SAFETY: The index identifies the selected audio stream; result owns a COM reference.
                    let decoded = unsafe { self.reader.GetCurrentMediaType(index) }
                        .map_err(backend("get changed audio type"))?;
                    if audio_format(&decoded)? != track.format {
                        return Err(Error::Unsupported(
                            "audio format changed during playback".into(),
                        ));
                    }
                }
                if let Some(sample) = sample
                    && let Some(frame) =
                        decode_audio(track.format, sample, timestamp, self.seek_floor)?
                {
                    return Ok(Some(frame));
                }
            } else if sample.is_some() {
                return Err(Error::Backend(
                    "Media Foundation returned an unselected stream".into(),
                ));
            }
        }
        if let Some(track) = &mut self.video {
            track.ended = true;
        }
        if let Some(track) = &mut self.audio {
            track.ended = true;
        }
        Ok(None)
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        let ticks = i64::try_from(position.as_nanos().div_ceil(100)).map_err(|_| {
            Error::InvalidData("seek position exceeds Media Foundation time range".into())
        })?;
        let variant = PROPVARIANT::from(ticks);
        // SAFETY: The initialized synchronous reader has no in-flight ReadSample on this
        // thread. GUID_NULL selects 100 ns units and variant holds a signed 64-bit position.
        unsafe {
            self.reader
                .Flush(MF_SOURCE_READER_ALL_STREAMS.0 as u32)
                .map_err(backend("flush Media Foundation source"))?;
            self.reader
                .SetCurrentPosition(&GUID::zeroed(), &variant)
                .map_err(backend("seek Media Foundation source"))?;
        }
        self.seek_floor = ticks;
        if let Some(track) = &mut self.video {
            track.ended = false;
        }
        if let Some(track) = &mut self.audio {
            track.ended = false;
        }
        Ok(())
    }
}

fn negotiate(
    reader: &IMFSourceReader,
    index: u32,
    major: &GUID,
    subtype: &GUID,
    pcm16: bool,
) -> Result<IMFMediaType> {
    // SAFETY: COM and MF are active. The created type accepts the listed attributes and
    // the initialized reader accepts a live type and a null reserved argument.
    unsafe {
        let request = MFCreateMediaType().map_err(backend("create output media type"))?;
        request
            .SetGUID(&MF_MT_MAJOR_TYPE, major)
            .map_err(backend("set output major type"))?;
        request
            .SetGUID(&MF_MT_SUBTYPE, subtype)
            .map_err(backend("set output subtype"))?;
        if pcm16 {
            request
                .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(backend("request PCM16"))?;
        }
        reader
            .SetStreamSelection(index, true)
            .map_err(backend("select source stream"))?;
        reader
            .SetCurrentMediaType(index, None, &request)
            .map_err(backend("select decoder output"))?;
        reader
            .GetCurrentMediaType(index)
            .map_err(backend("get negotiated media type"))
    }
}

fn video_layout(decoded: &IMFMediaType, native: &IMFMediaType) -> Result<VideoLayout> {
    // SAFETY: Both COM references are live. The keys identify scalar/GUID attributes only.
    let (subtype, packed_size, stride, matrix, range) = unsafe {
        (
            decoded
                .GetGUID(&MF_MT_SUBTYPE)
                .map_err(backend("get decoded video subtype"))?,
            decoded
                .GetUINT64(&MF_MT_FRAME_SIZE)
                .map_err(backend("get decoded frame size"))?,
            decoded.GetUINT32(&MF_MT_DEFAULT_STRIDE).ok(),
            video_attribute(decoded, native, &MF_MT_YUV_MATRIX),
            video_attribute(decoded, native, &MF_MT_VIDEO_NOMINAL_RANGE),
        )
    };
    if subtype != MFVideoFormat_NV12 {
        return Err(Error::Unsupported(
            "Media Foundation did not negotiate NV12".into(),
        ));
    }
    let (width, height) = ((packed_size >> 32) as u32, packed_size as u32);
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(Error::Unsupported(
            "NV12 video requires nonzero even dimensions".into(),
        ));
    }
    let stride = match stride {
        Some(stride) => stride as i32,
        // SAFETY: The low 32 bits of this format GUID are the documented NV12 FOURCC.
        None => unsafe { MFGetStrideForBitmapInfoHeader(MFVideoFormat_NV12.data1, width) }
            .map_err(backend("calculate NV12 stride"))?,
    };
    if stride <= 0 || (stride as u32) < width {
        return Err(Error::InvalidData(
            "invalid Media Foundation NV12 stride".into(),
        ));
    }
    let matrix = match matrix.map(MFVideoTransferMatrix) {
        Some(BT601) => ColorMatrix::Bt601,
        Some(BT709) => ColorMatrix::Bt709,
        Some(BT2020_10 | BT2020_12) => ColorMatrix::Bt2020,
        None if height <= 576 => ColorMatrix::Bt601,
        None => ColorMatrix::Bt709,
        _ => {
            return Err(Error::Unsupported(
                "unsupported Media Foundation YUV matrix".into(),
            ));
        }
    };
    let range = match range.map(MFNominalRange) {
        Some(FULL_RANGE) => ColorRange::Full,
        Some(LIMITED_RANGE) | None => ColorRange::Limited,
        _ => {
            return Err(Error::Unsupported(
                "unsupported Media Foundation nominal range".into(),
            ));
        }
    };
    Ok(VideoLayout {
        format: VideoFormat {
            width,
            height,
            pixel_format: PixelFormat::Nv12,
            matrix,
            range,
        },
        stride: stride as usize,
    })
}

fn video_attribute(decoded: &IMFMediaType, native: &IMFMediaType, key: &GUID) -> Option<i32> {
    for media_type in [decoded, native] {
        // SAFETY: The caller supplies a scalar attribute key and both types are live.
        if let Ok(value) = unsafe { media_type.GetUINT32(key) }
            && value != 0
        {
            return Some(value as i32);
        }
    }
    None
}

fn audio_format(decoded: &IMFMediaType) -> Result<AudioFormat> {
    // SAFETY: decoded owns a live COM reference and each key requests a scalar/GUID attribute.
    let (subtype, bits, alignment, sample_rate, channels) = unsafe {
        (
            decoded
                .GetGUID(&MF_MT_SUBTYPE)
                .map_err(backend("get decoded audio subtype"))?,
            decoded
                .GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)
                .map_err(backend("get PCM sample size"))?,
            decoded
                .GetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT)
                .map_err(backend("get PCM alignment"))?,
            decoded
                .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                .map_err(backend("get PCM sample rate"))?,
            decoded
                .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                .map_err(backend("get PCM channels"))?,
        )
    };
    if subtype != MFAudioFormat_PCM || bits != 16 || channels.checked_mul(2) != Some(alignment) {
        return Err(Error::Unsupported(
            "Media Foundation did not negotiate interleaved PCM16".into(),
        ));
    }
    let channels = u16::try_from(channels)
        .map_err(|_| Error::InvalidData("decoded audio channel count is out of range".into()))?;
    if channels == 0 || sample_rate == 0 {
        return Err(Error::InvalidData(
            "invalid Media Foundation audio format".into(),
        ));
    }
    Ok(AudioFormat {
        sample_rate,
        channels,
    })
}

fn decode_video(layout: &VideoLayout, sample: IMFSample, ticks: u64) -> Result<MediaFrame> {
    let VideoFormat { width, height, .. } = layout.format;
    let width_bytes = width as usize;
    let height_rows = height as usize;
    // SAFETY: The sample is live and ConvertToContiguousBuffer returns an owning reference.
    let buffer =
        unsafe { sample.ConvertToContiguousBuffer() }.map_err(backend("get video buffer"))?;
    let (bytes, stride) = match buffer.cast::<IMF2DBuffer>() {
        Ok(two_dimensional) => {
            let packed_len = nv12_size(width_bytes, height_rows)?;
            // SAFETY: The buffer owns the decoded surface. The method reports its packed byte length.
            let length = unsafe { two_dimensional.GetContiguousLength() }
                .map_err(backend("get packed NV12 length"))? as usize;
            if length != packed_len || u32::try_from(length).is_err() {
                return Err(Error::InvalidData(
                    "packed NV12 buffer size disagrees with media type".into(),
                ));
            }
            let mut packed = zeroed_bytes(length)?;
            // SAFETY: The destination is writable and has the exact reported length; this copy
            // removes the surface pitch padding and takes no Rust view into the driver buffer.
            unsafe { two_dimensional.ContiguousCopyTo(&mut packed) }
                .map_err(backend("copy packed NV12"))?;
            (packed, width_bytes)
        }
        Err(_) => {
            let required = nv12_size(layout.stride, height_rows)?;
            let bytes = with_locked_bytes(&buffer, |bytes| {
                let bytes = bytes
                    .get(..required)
                    .ok_or_else(|| Error::InvalidData("truncated decoded NV12 sample".into()))?;
                let mut result = zeroed_bytes(required)?;
                result.copy_from_slice(bytes);
                Ok(result)
            })?;
            (bytes, layout.stride)
        }
    };
    let mut luma = bytes;
    let chroma = luma.split_off(stride * height_rows);
    Ok(MediaFrame::Video(VideoFrame {
        timestamp: ticks_to_duration(ticks),
        format: layout.format,
        data: VideoData::Cpu(vec![
            VideoPlane {
                width,
                height,
                stride,
                bytes: luma,
            },
            VideoPlane {
                width: width / 2,
                height: height / 2,
                stride,
                bytes: chroma,
            },
        ]),
    }))
}

fn nv12_size(stride: usize, height: usize) -> Result<usize> {
    stride
        .checked_mul(height)
        .and_then(|luma| luma.checked_add(luma / 2))
        .ok_or_else(|| Error::InvalidData("decoded NV12 dimensions overflow".into()))
}

fn decode_audio(
    format: AudioFormat,
    sample: IMFSample,
    ticks: i64,
    floor: i64,
) -> Result<Option<MediaFrame>> {
    // SAFETY: The sample is live and ConvertToContiguousBuffer returns an owning reference.
    let buffer =
        unsafe { sample.ConvertToContiguousBuffer() }.map_err(backend("get audio buffer"))?;
    with_locked_bytes(&buffer, |bytes| {
        let frame_size = usize::from(format.channels) * 2;
        if !bytes.len().is_multiple_of(frame_size) {
            return Err(Error::InvalidData(
                "decoded PCM sample ends mid-frame".into(),
            ));
        }
        let rate = u128::from(format.sample_rate);
        let delta = (i128::from(floor) - i128::from(ticks)).max(0) as u128;
        let trim = (delta * rate).div_ceil(TICKS_PER_SECOND);
        if trim >= (bytes.len() / frame_size) as u128 {
            return Ok(None);
        }
        let timestamp = i128::from(ticks) + (trim * TICKS_PER_SECOND / rate) as i128;
        let samples = bytes[trim as usize * frame_size..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| f32::from(i16::from_le_bytes(pair)) / 32768.0)
            .collect();
        Ok(Some(MediaFrame::Audio(AudioBlock {
            timestamp: ticks_to_duration(timestamp as u64),
            format,
            samples,
        })))
    })
}

fn with_locked_bytes<T>(
    buffer: &IMFMediaBuffer,
    read: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<T> {
    struct Lock<'a>(&'a IMFMediaBuffer);
    impl Drop for Lock<'_> {
        fn drop(&mut self) {
            // SAFETY: Successful Lock created this guard; no borrowed bytes leave the closure.
            let _ = unsafe { self.0.Unlock() };
        }
    }
    let mut data = std::ptr::null_mut();
    let (mut maximum, mut current) = (0, 0);
    // SAFETY: The out parameters are initialized writable locals, and buffer remains live
    // and locked until the guard below is dropped, including on early returns.
    unsafe { buffer.Lock(&mut data, Some(&mut maximum), Some(&mut current)) }
        .map_err(backend("lock decoded buffer"))?;
    let _lock = Lock(buffer);
    if current == 0 {
        return read(&[]);
    }
    if data.is_null() || current > maximum || current as usize > isize::MAX as usize {
        return Err(Error::InvalidData("invalid decoded buffer extent".into()));
    }
    // SAFETY: IMFMediaBuffer::Lock guarantees the current initialized byte extent of
    // one allocation until Unlock. While locked, this code only reads those bytes.
    read(unsafe { std::slice::from_raw_parts(data, current as usize) })
}

fn zeroed_bytes(length: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| Error::Backend("cannot allocate decoded video buffer".into()))?;
    bytes.resize(length, 0);
    Ok(bytes)
}

fn ticks_to_duration(ticks: u64) -> Duration {
    let per_second = TICKS_PER_SECOND as u64;
    Duration::new(ticks / per_second, (ticks % per_second) as u32 * 100)
}

fn backend(operation: &'static str) -> impl FnOnce(windows::core::Error) -> Error {
    move |error| Error::Backend(format!("{operation}: {error}"))
}
