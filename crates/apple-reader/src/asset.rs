use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path, ptr::NonNull, time::Duration};

use objc2::{
    AnyThread,
    rc::{Retained, autoreleasepool},
    runtime::AnyObject,
};
use objc2_av_foundation::{
    AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput, AVAssetTrack, AVMediaType,
    AVMediaTypeAudio, AVMediaTypeVideo, AVURLAsset, AVURLAssetPreferPreciseDurationAndTimingKey,
};
use objc2_avf_audio::{
    AVFormatIDKey, AVLinearPCMBitDepthKey, AVLinearPCMIsBigEndianKey, AVLinearPCMIsFloatKey,
    AVLinearPCMIsNonInterleaved,
};
use objc2_core_audio_types::{
    kAudioFormatLinearPCM, kAudioFormatMPEG4AAC, kAudioFormatMPEG4AAC_ELD, kAudioFormatMPEG4AAC_HE,
    kAudioFormatMPEG4AAC_HE_V2, kAudioFormatMPEG4AAC_LD,
};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMTimeRange, kCMTimePositiveInfinity,
    kCMVideoCodecType_H264,
};
use objc2_core_video::{kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA};
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSString, NSURL};
use playback_core::{
    AudioBlock, Error, MediaFrame, MediaInfo, PixelFormat, Reader, ReaderCapability, ReaderFactory,
    Result, VideoFrame,
};

use crate::sample::{decode_audio, decode_video, media_nanoseconds};

const NANOSECONDS_PER_SECOND: i32 = 1_000_000_000;

/// Opens local MP4 files containing H.264 video, AAC audio, or both.
#[derive(Clone, Copy, Debug, Default)]
pub struct AssetReaderFactory;

impl ReaderFactory for AssetReaderFactory {
    fn id(&self) -> &str {
        "avfoundation"
    }

    fn capabilities(&self) -> &[ReaderCapability] {
        &[ReaderCapability {
            extensions: &["mp4"],
            video: &[PixelFormat::Bgra8],
            audio: true,
        }]
    }

    fn open(&self, path: &Path) -> Result<Box<dyn Reader>> {
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
        {
            return Err(Error::Unsupported(
                "AVFoundation reader expects an MP4 path".into(),
            ));
        }
        if !std::fs::metadata(path).map_err(Error::Io)?.is_file() {
            return Err(Error::Unsupported(
                "AVFoundation reader expects a regular file".into(),
            ));
        }
        let path = std::path::absolute(path).map_err(Error::Io)?;
        autoreleasepool(|_| {
            AssetReader::open(&path).map(|reader| Box::new(reader) as Box<dyn Reader>)
        })
    }
}

struct AssetReader {
    active: Option<Active>,
    asset: Retained<AVURLAsset>,
    video: Option<Retained<AVAssetTrack>>,
    audio: Option<Retained<AVAssetTrack>>,
    info: MediaInfo,
}

impl AssetReader {
    #[allow(deprecated)] // These synchronous local-file APIs fit the ReaderFactory contract.
    fn open(path: &Path) -> Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| Error::InvalidData("MP4 path contains a NUL byte".into()))?;
        let pointer = NonNull::new(path.as_ptr().cast_mut())
            .ok_or_else(|| Error::InvalidData("MP4 path has no native representation".into()))?;
        // SAFETY: CString holds a terminated native path throughout the call. It has already
        // been checked to be a regular file and the URL is absolute.
        let url = unsafe {
            NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
                pointer, false, None,
            )
        };
        // SAFETY: The framework exports immutable NSStrings for these constants.
        let (precise, video_type, audio_type) = unsafe {
            (
                AVURLAssetPreferPreciseDurationAndTimingKey,
                AVMediaTypeVideo,
                AVMediaTypeAudio,
            )
        };
        let enabled = NSNumber::new_bool(true);
        let options = NSDictionary::from_slices(&[precise], &[enabled.as_ref() as &AnyObject]);
        // SAFETY: The decoded options dictionary uses an AVURLAsset key and NSNumber value.
        let asset = unsafe { AVURLAsset::URLAssetWithURL_options(&url, Some(&options)) };
        let video = video_type.and_then(|kind| find_track(&asset, kind, &[kCMVideoCodecType_H264]));
        let audio = audio_type.and_then(|kind| {
            find_track(
                &asset,
                kind,
                &[
                    kAudioFormatMPEG4AAC,
                    kAudioFormatMPEG4AAC_HE,
                    kAudioFormatMPEG4AAC_HE_V2,
                    kAudioFormatMPEG4AAC_LD,
                    kAudioFormatMPEG4AAC_ELD,
                ],
            )
        });
        if video.is_none() && audio.is_none() {
            return Err(Error::Unsupported(
                "MP4 has no supported H.264 or AAC track".into(),
            ));
        }
        // SAFETY: The asset is alive and its duration is returned by value.
        let duration = media_nanoseconds(unsafe { asset.duration() })
            .and_then(|nanos| u64::try_from(nanos).ok())
            .map(Duration::from_nanos);
        let mut active = Active::start(&asset, video.as_deref(), audio.as_deref(), Duration::ZERO)?;
        active.fill()?;
        let info = MediaInfo {
            video: active.video_frame.as_ref().map(|frame| frame.format),
            audio: active.audio_block.as_ref().map(|block| block.format),
            duration,
        };
        if info.video.is_none() && info.audio.is_none() {
            return Err(Error::InvalidData(
                "AVFoundation decoded no samples from MP4".into(),
            ));
        }
        Ok(Self {
            active: Some(active),
            asset,
            video,
            audio,
            info,
        })
    }
}

impl Reader for AssetReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next(&mut self) -> Result<Option<MediaFrame>> {
        autoreleasepool(|_| {
            let Some(active) = &mut self.active else {
                return Ok(None);
            };
            active.fill()?;
            if active
                .video_frame
                .as_ref()
                .is_some_and(|frame| Some(frame.format) != self.info.video)
                || active
                    .audio_block
                    .as_ref()
                    .is_some_and(|block| Some(block.format) != self.info.audio)
            {
                return Err(Error::Unsupported(
                    "AVFoundation output format changed during playback".into(),
                ));
            }
            if active.video_frame.as_ref().is_some_and(|frame| {
                active
                    .audio_block
                    .as_ref()
                    .is_none_or(|block| frame.timestamp <= block.timestamp)
            }) {
                return Ok(active.video_frame.take().map(MediaFrame::Video));
            }
            let next = active.audio_block.take().map(MediaFrame::Audio);
            if next.is_none() {
                self.active = None;
            }
            Ok(next)
        })
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        autoreleasepool(|_| {
            if self
                .info
                .duration
                .is_some_and(|duration| position >= duration)
            {
                self.active = None;
            } else {
                let active = Active::start(
                    &self.asset,
                    self.video.as_deref(),
                    self.audio.as_deref(),
                    position,
                )?;
                self.active = Some(active);
            }
            Ok(())
        })
    }
}

struct Active {
    reader: Retained<AVAssetReader>,
    video: Option<Retained<AVAssetReaderTrackOutput>>,
    audio: Option<Retained<AVAssetReaderTrackOutput>>,
    video_frame: Option<VideoFrame>,
    audio_block: Option<AudioBlock>,
    floor: i128,
}

impl Active {
    fn start(
        asset: &AVURLAsset,
        video: Option<&AVAssetTrack>,
        audio: Option<&AVAssetTrack>,
        position: Duration,
    ) -> Result<Self> {
        let floor = i64::try_from(position.as_nanos())
            .map_err(|_| Error::InvalidData("seek time exceeds AVFoundation range".into()))?;
        // SAFETY: Uses a newly allocated reader and an immutable asset that remains owned by
        // AssetReader. The binding captures the native NSError out argument.
        let reader = unsafe { AVAssetReader::initWithAsset_error(AVAssetReader::alloc(), asset) }
            .map_err(|error| error_message("create AVAssetReader", &error))?;
        let video = video
            .map(|track| add_output(&reader, track, &video_settings()))
            .transpose()?;
        let audio = audio
            .map(|track| {
                let settings = audio_settings()?;
                add_output(&reader, track, &settings)
            })
            .transpose()?;
        if floor > 0 {
            // SAFETY: The seek time uses a positive scale and epoch zero. A positive infinite
            // duration reads to the asset's end. The reader is new and has not started.
            unsafe {
                let start = CMTime::new(floor, NANOSECONDS_PER_SECOND);
                reader.setTimeRange(CMTimeRange::new(start, kCMTimePositiveInfinity));
            }
        }
        // SAFETY: This new reader has never started and all its outputs were validated and attached.
        if !unsafe { reader.startReading() } {
            return Err(reader_error(&reader, "start AVAssetReader"));
        }
        Ok(Self {
            reader,
            video,
            audio,
            video_frame: None,
            audio_block: None,
            floor: i128::from(floor),
        })
    }

    fn fill(&mut self) -> Result<()> {
        if self.video_frame.is_none() {
            self.video_frame = next_output(&self.reader, &mut self.video, |sample| {
                decode_video(sample, self.floor)
            })?;
        }
        if self.audio_block.is_none() {
            self.audio_block = next_output(&self.reader, &mut self.audio, |sample| {
                decode_audio(sample, self.floor)
            })?;
        }
        Ok(())
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        autoreleasepool(|_| {
            // SAFETY: The reader is live and used only on this thread. Cancel stops read-ahead
            // when dropping before EOF. A completed or failed reader has no active work.
            unsafe {
                if self.reader.status() == AVAssetReaderStatus::Reading {
                    self.reader.cancelReading();
                }
            }
        });
    }
}

#[allow(deprecated)] // A synchronous probe is used only for a local URL.
fn find_track(
    asset: &AVURLAsset,
    media_type: &AVMediaType,
    codecs: &[u32],
) -> Option<Retained<AVAssetTrack>> {
    // SAFETY: media_type is an AVFoundation media type constant, and asset is retained.
    let candidates = unsafe { asset.tracksWithMediaType(media_type) };
    for index in 0..candidates.count() {
        let track = candidates.objectAtIndex(index);
        // SAFETY: track is live and belongs to asset. Apple documents this immutable NSArray
        // as a collection of CoreMedia CMFormatDescription objects.
        let descriptions = unsafe { track.formatDescriptions() };
        if descriptions.count() > 0
            && (0..descriptions.count()).all(|index| {
                let raw = descriptions.objectAtIndex(index);
                // SAFETY: This is a CMFormatDescription stored in the documented format list. raw
                // owns it until the subtype is copied out.
                let codec = unsafe {
                    (&*std::ptr::from_ref(&*raw).cast::<CMFormatDescription>()).media_sub_type()
                };
                codecs.contains(&codec)
            })
        {
            return Some(track);
        }
    }
    None
}

fn video_settings() -> Retained<NSDictionary<NSString, AnyObject>> {
    // SAFETY: The framework's immutable CFString key is toll-free bridged with NSString.
    let key = unsafe { &*std::ptr::from_ref(kCVPixelBufferPixelFormatTypeKey).cast::<NSString>() };
    let value = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
    NSDictionary::from_slices(&[key], &[value.as_ref() as &AnyObject])
}

fn audio_settings() -> Result<Retained<NSDictionary<NSString, AnyObject>>> {
    // SAFETY: These immutable AVFoundation settings keys are exported by the framework.
    let keys = unsafe {
        [
            AVFormatIDKey,
            AVLinearPCMBitDepthKey,
            AVLinearPCMIsFloatKey,
            AVLinearPCMIsBigEndianKey,
            AVLinearPCMIsNonInterleaved,
        ]
    };
    let [
        Some(format),
        Some(depth),
        Some(float),
        Some(big_endian),
        Some(noninterleaved),
    ] = keys
    else {
        return Err(Error::Backend(
            "AVFoundation linear PCM settings are unavailable".into(),
        ));
    };
    let values = [
        NSNumber::new_u32(kAudioFormatLinearPCM),
        NSNumber::new_u32(32),
        NSNumber::new_bool(true),
        NSNumber::new_bool(false),
        NSNumber::new_bool(false),
    ];
    Ok(NSDictionary::from_slices(
        &[format, depth, float, big_endian, noninterleaved],
        &values.each_ref().map(|value| value.as_ref() as &AnyObject),
    ))
}

fn add_output(
    reader: &AVAssetReader,
    track: &AVAssetTrack,
    settings: &NSDictionary<NSString, AnyObject>,
) -> Result<Retained<AVAssetReaderTrackOutput>> {
    // SAFETY: The track belongs to the reader's asset. The supplied dictionary contains
    // documented settings for the track's media type and requests uncompressed samples.
    let output = unsafe {
        AVAssetReaderTrackOutput::initWithTrack_outputSettings(
            AVAssetReaderTrackOutput::alloc(),
            track,
            Some(settings),
        )
    };
    // SAFETY: The new output is not shared and has not been attached. Rust never mutates the
    // sample data, so AVFoundation can lend its original buffers.
    unsafe { output.setAlwaysCopiesSampleData(false) };
    // SAFETY: Both objects are live. Addition happens exactly once before start, when accepted.
    unsafe {
        if !reader.canAddOutput(&output) {
            return Err(Error::Unsupported(
                "AVFoundation rejected a decoded track output".into(),
            ));
        }
        reader.addOutput(&output);
    }
    Ok(output)
}

fn next_output<T>(
    reader: &AVAssetReader,
    output: &mut Option<Retained<AVAssetReaderTrackOutput>>,
    decode: impl Fn(&CMSampleBuffer) -> Result<Option<T>>,
) -> Result<Option<T>> {
    while let Some(active) = output {
        // SAFETY: The output is attached to the live reader, which was started on this thread.
        if let Some(sample) = unsafe { active.copyNextSampleBuffer() } {
            if let Some(frame) = decode(&sample)? {
                return Ok(Some(frame));
            }
        } else {
            // SAFETY: The reader is live and returns its current status by value.
            let status = unsafe { reader.status() };
            if matches!(
                status,
                AVAssetReaderStatus::Failed | AVAssetReaderStatus::Cancelled
            ) {
                return Err(reader_error(reader, "read AVFoundation sample"));
            }
            *output = None;
        }
    }
    Ok(None)
}

fn reader_error(reader: &AVAssetReader, operation: &str) -> Error {
    // SAFETY: reader is live. It returns an owning reference if an NSError is present.
    unsafe { reader.error() }.map_or_else(
        || Error::Backend(operation.into()),
        |error| error_message(operation, &error),
    )
}

fn error_message(operation: &str, error: &NSError) -> Error {
    Error::Backend(format!("{operation} ({})", error.localizedDescription()))
}
