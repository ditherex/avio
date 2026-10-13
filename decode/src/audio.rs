//! Audio decoder: demux + decode the best audio stream into PTS-tagged PCM.
//!
//! The software-only mirror of [`VideoDecoder`](crate::decoder::VideoDecoder):
//! opens a container via [`Demuxer`], selects the first audio stream, and runs
//! the send-packet / receive-frame loop, returning [`AudioFrame`]s that carry
//! the decoded samples (copied into an owned buffer, so a frame is freely
//! `Send` and can be handed to an audio backend without lifetime gymnastics).
//!
//! Audio is never hardware-decoded (mpv only HW-accelerates video), so there is
//! no `HwDeviceCtx` / `get_format` machinery here.
//!
//! # References (mpv source)
//!
//! * `audio/decode/ad_lavc.c` — `init`, `decode_packet`, `filter_output`:
//!   the same send/receive loop, with `avcodec_send_packet(NULL)` on EOF.
//! * `demux/demux.c` — stream selection via the best-audio-stream heuristic.

use crate::{demux::Demuxer, DecodeError};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

// ── AVERROR helpers ──────────────────────────────────────────────────────────

/// `AVERROR(EAGAIN)` — the decoder needs more input before it can produce
/// a frame. Not an error; the caller should send another packet.
// errno EAGAIN differs per OS (Linux/Windows: 11; macOS: 35) — a single
// hardcoded value miscompares on the other platforms.
#[cfg(target_os = "macos")]
const AVERROR_EAGAIN: i32 = -35;
#[cfg(not(target_os = "macos"))]
const AVERROR_EAGAIN: i32 = -11;

// ── AudioFrame ───────────────────────────────────────────────────────────────

/// A single decoded audio frame: PTS-tagged PCM samples in the decoder's
/// sample format.
///
/// The samples are copied out of the `AVFrame` at decode time (audio is small
/// and the data is handed to backends by value), so an [`AudioFrame`] owns its
/// buffer and is freely movable between threads.
pub struct AudioFrame {
    /// Presentation timestamp in microseconds (from `AVFrame::pts`).
    pub pts_us: i64,
    /// Sample rate in Hz (e.g. 48000).
    pub sample_rate: u32,
    /// Number of channels.
    pub channels: u32,
    /// Sample format (`AV_SAMPLE_FMT_*` value as i32, e.g. `S16` = 1).
    pub sample_fmt: i32,
    /// Number of samples in this frame (per channel).
    pub nb_samples: u32,
    /// Decoded sample bytes, plane-by-plane concatenated (planar formats) or
    /// interleaved (packed formats), exactly as the decoder produced them.
    pub data: Vec<u8>,
    /// Frame sequence number since the start of the stream (0-based).
    pub frame_number: u64,
}

impl AudioFrame {
    /// PTS as seconds (floating point, for display / clock maths).
    pub fn pts_seconds(&self) -> f64 {
        self.pts_us as f64 / 1_000_000.0
    }

    /// Playback duration of this frame in seconds.
    pub fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.nb_samples as f64 / self.sample_rate as f64
        }
    }

    /// Total number of samples across all channels in this frame.
    pub fn total_samples(&self) -> u64 {
        self.nb_samples as u64 * self.channels as u64
    }

    /// Bytes per sample for the frame's format (0 if unknown).
    pub fn bytes_per_sample(&self) -> u32 {
        let bps = bytes_per_sample(self.sample_fmt);
        bps.max(0) as u32
    }
}

impl std::fmt::Debug for AudioFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioFrame")
            .field("pts_us", &self.pts_us)
            .field("pts_seconds", &self.pts_seconds())
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("sample_fmt", &self.sample_fmt)
            .field("nb_samples", &self.nb_samples)
            .field("data_len", &self.data.len())
            .field("frame_number", &self.frame_number)
            .finish()
    }
}

impl engine_core::sync::TimedChunk for AudioFrame {
    fn pts_us(&self) -> i64 {
        self.pts_us
    }
}

/// Bytes per sample for an `AV_SAMPLE_FMT_*` value, or 0 when unknown.
#[cfg(feature = "ffmpeg")]
fn bytes_per_sample(fmt: i32) -> i32 {
    if fmt < 0 {
        return 0;
    }
    // SAFETY: `AVSampleFormat` is a C enum stored as i32; transmuting the raw
    // value is exactly what ffmpeg-sys-next does internally.
    let f = unsafe { std::mem::transmute::<i32, ffmpeg_sys_next::AVSampleFormat>(fmt) };
    unsafe { ffmpeg_sys_next::av_get_bytes_per_sample(f) }
}

/// Fallback for builds without the `ffmpeg` feature: the standard
/// `AV_SAMPLE_FMT_*` values have a fixed size; anything outside is unknown (0).
#[cfg(not(feature = "ffmpeg"))]
fn bytes_per_sample(fmt: i32) -> i32 {
    match fmt {
        0 | 5 => 1,         // U8 / U8P
        1 | 6 => 2,         // S16 / S16P
        2 | 3 | 7 | 8 => 4, // S32 / FLT / S32P / FLTP
        4 | 9 => 8,         // DBL / DBLP
        _ => 0,
    }
}

// ── AudioDecoder ─────────────────────────────────────────────────────────────

/// Audio decoder: demuxer + `AVCodecContext` for the first audio stream.
///
/// Call [`decode_one_frame`][AudioDecoder::decode_one_frame] in a loop until it
/// returns `Ok(None)` (EOF). Seek flushes the codec exactly like the video
/// path (`VideoDecoder::seek`).
pub struct AudioDecoder {
    demuxer: Demuxer,
    audio_stream_idx: i32,
    frame_number: u64,
    flushing: bool, // true once EOF packet has been sent

    #[cfg(feature = "ffmpeg")]
    codec_ctx: *mut ffmpeg_sys_next::AVCodecContext,
    #[cfg(feature = "ffmpeg")]
    av_frame: *mut ffmpeg_sys_next::AVFrame,
    /// Timebase of the selected audio stream (`AVStream::time_base`).
    #[cfg(feature = "ffmpeg")]
    time_base: ffmpeg_sys_next::AVRational,
}

// SAFETY: all raw pointers are owned exclusively by this struct and not shared
// across threads. Moving `AudioDecoder` to a decode thread is safe.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for AudioDecoder {}

impl Drop for AudioDecoder {
    fn drop(&mut self) {
        #[cfg(feature = "ffmpeg")]
        // SAFETY: Both allocations are owned by this struct; Drop runs exactly once.
        unsafe {
            if !self.av_frame.is_null() {
                ffmpeg_sys_next::av_frame_free(&mut self.av_frame);
            }
            if !self.codec_ctx.is_null() {
                ffmpeg_sys_next::avcodec_free_context(&mut self.codec_ctx);
            }
        }
    }
}

impl AudioDecoder {
    /// Open a media file and prepare the audio decoder for its first audio
    /// stream.
    ///
    /// `interrupt` is a shared cancellation flag installed on the demuxer's
    /// `AVIOInterruptCB`; set it to abort a decode thread blocked in I/O.
    pub fn open(path: &str, interrupt: Arc<AtomicBool>) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (path, interrupt);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            use ffmpeg_sys_next::*;

            // ── 1. Open the container ────────────────────────────────────
            let demuxer = Demuxer::open(path, crate::HwAccelKind::Software, interrupt)?;

            // ── 2. Select the first audio stream (mpv best-stream heuristic) ─
            let (audio_stream_idx, codec_id, time_base) = demuxer
                .streams()
                .iter()
                .find(|s| !s.is_video)
                .filter(|s| {
                    // Only real audio streams qualify (not subtitles/data).
                    let fmt_ctx = demuxer.as_ptr();
                    let st = unsafe { *(*fmt_ctx).streams.add(s.index as usize) };
                    unsafe { (*(*st).codecpar).codec_type == AVMediaType::AVMEDIA_TYPE_AUDIO }
                })
                .map(|s| {
                    let fmt_ctx = demuxer.as_ptr();
                    let st = unsafe { *(*fmt_ctx).streams.add(s.index as usize) };
                    let tb = unsafe { (*st).time_base };
                    (s.index as i32, s.codec_id, tb)
                })
                .ok_or_else(|| DecodeError::NoAudioStream {
                    path: path.to_owned(),
                })?;

            // ── 3. Open the codec ────────────────────────────────────────
            let codec =
                unsafe { avcodec_find_decoder(std::mem::transmute::<u32, AVCodecID>(codec_id)) };
            if codec.is_null() {
                return Err(DecodeError::HwAccelInit {
                    accel: crate::HwAccelKind::Software,
                    msg: format!("no audio decoder for codec_id={codec_id}"),
                });
            }

            let codec_ctx = unsafe { avcodec_alloc_context3(codec) };
            if codec_ctx.is_null() {
                return Err(DecodeError::HwAccelInit {
                    accel: crate::HwAccelKind::Software,
                    msg: "avcodec_alloc_context3 failed (OOM)".into(),
                });
            }

            let fmt_ctx = demuxer.as_ptr();
            let codecpar =
                unsafe { (*(*(*fmt_ctx).streams.add(audio_stream_idx as usize))).codecpar };
            let ret = unsafe { avcodec_parameters_to_context(codec_ctx, codecpar) };
            if ret < 0 {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: crate::HwAccelKind::Software,
                    msg: format!("avcodec_parameters_to_context failed (ret={ret})"),
                });
            }

            let ret = unsafe { avcodec_open2(codec_ctx, codec, std::ptr::null_mut()) };
            if ret < 0 {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: crate::HwAccelKind::Software,
                    msg: format!("avcodec_open2 failed (ret={ret})"),
                });
            }

            // ── 4. Allocate a reusable AVFrame ───────────────────────────
            let av_frame = unsafe { av_frame_alloc() };
            if av_frame.is_null() {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: crate::HwAccelKind::Software,
                    msg: "av_frame_alloc failed (OOM)".into(),
                });
            }

            tracing::info!(
                path,
                codec_id,
                stream = audio_stream_idx,
                "audio decoder opened"
            );

            Ok(AudioDecoder {
                demuxer,
                audio_stream_idx,
                frame_number: 0,
                flushing: false,
                codec_ctx,
                av_frame,
                time_base,
            })
        }
    }

    /// Decode and return the next available audio frame.
    ///
    /// Returns `Ok(None)` when the stream is fully drained (EOF + decoder
    /// flushed). Returns `Err` on a hard decode error.
    pub fn decode_one_frame(&mut self) -> Result<Option<AudioFrame>, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        return Err(DecodeError::NotBuilt);

        #[cfg(feature = "ffmpeg")]
        {
            use ffmpeg_sys_next::*;

            loop {
                // ── Try to pull a frame from the decoder first ─────────
                let ret = unsafe { avcodec_receive_frame(self.codec_ctx, self.av_frame) };

                if ret == 0 {
                    let frame = self.extract_frame()?;
                    return Ok(Some(frame));
                }

                if ret == AVERROR_EOF {
                    return Ok(None);
                }

                if ret != AVERROR_EAGAIN {
                    return Err(DecodeError::ReceiveFrame(ret));
                }

                if self.flushing {
                    continue; // drain until AVERROR_EOF
                }

                // ── Read the next packet from the demuxer ──────────────
                match self.demuxer.read_packet()? {
                    None => {
                        let ret = unsafe { avcodec_send_packet(self.codec_ctx, std::ptr::null()) };
                        if ret < 0 && ret != AVERROR_EAGAIN {
                            return Err(DecodeError::ReceiveFrame(ret));
                        }
                        self.flushing = true;
                    }
                    Some(pkt) => {
                        if pkt.stream_index as i32 != self.audio_stream_idx {
                            continue; // skip video/subtitle packets
                        }
                        let av_pkt = pkt.av_packet_ptr as *const AVPacket;
                        let ret = unsafe { avcodec_send_packet(self.codec_ctx, av_pkt) };
                        if ret < 0 && ret != AVERROR_EAGAIN {
                            return Err(DecodeError::ReceiveFrame(ret));
                        }
                    }
                }
            }
        }
    }

    /// Reference to the stream list from the underlying demuxer.
    pub fn streams(&self) -> &[crate::demux::StreamInfo] {
        self.demuxer.streams()
    }

    /// Seek to `target_us` microseconds from the start of the file.
    ///
    /// Snaps to the nearest preceding keyframe and flushes the codec so the
    /// next [`decode_one_frame`](AudioDecoder::decode_one_frame) calls decode
    /// from the seek target.
    pub fn seek(&mut self, target_us: i64) -> Result<(), DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = target_us;
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            self.demuxer.seek(target_us)?;
            // SAFETY: codec_ctx is owned by this struct and valid for its
            // lifetime; flush_buffers only resets internal decoder state.
            unsafe { ffmpeg_sys_next::avcodec_flush_buffers(self.codec_ctx) };
            self.flushing = false;
            Ok(())
        }
    }

    // ── Private helpers ──────────────────────────────────────────────────

    /// Extract an [`AudioFrame`] from the current `av_frame` contents and unref
    /// it. Samples are copied into an owned buffer (see [`AudioFrame`]).
    #[cfg(feature = "ffmpeg")]
    fn extract_frame(&mut self) -> Result<AudioFrame, DecodeError> {
        use ffmpeg_sys_next::*;

        // SAFETY: self.av_frame was successfully filled by avcodec_receive_frame.
        let frame = unsafe { &*self.av_frame };
        let fmt = frame.format; // AVSampleFormat as i32

        let pts_us = if frame.pts != AV_NOPTS_VALUE {
            unsafe {
                av_rescale_q(
                    frame.pts,
                    self.time_base,
                    AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                )
            }
        } else {
            -1
        };

        let sample_rate = frame.sample_rate.max(0) as u32;
        let channels = frame.ch_layout.nb_channels.max(0) as u32;
        let nb_samples = frame.nb_samples.max(0) as u32;
        let data = copy_audio_samples(frame, fmt, channels, nb_samples)?;

        unsafe { av_frame_unref(self.av_frame) };
        let frame_number = self.frame_number;
        self.frame_number += 1;

        Ok(AudioFrame {
            pts_us,
            sample_rate,
            channels,
            sample_fmt: fmt,
            nb_samples,
            data,
            frame_number,
        })
    }
}

/// Copy decoded samples out of an `AVFrame` into an owned buffer.
///
/// Planar formats are stored plane-by-plane (plane 0, then plane 1, …); packed
/// formats are stored interleaved. Each plane holds `nb_samples * bps` bytes.
#[cfg(feature = "ffmpeg")]
fn copy_audio_samples(
    frame: &ffmpeg_sys_next::AVFrame,
    fmt: i32,
    channels: u32,
    nb_samples: u32,
) -> Result<Vec<u8>, DecodeError> {
    use ffmpeg_sys_next::*;

    let bps = bytes_per_sample(fmt);
    if bps <= 0 {
        return Err(DecodeError::SurfaceExtract(format!(
            "unsupported sample format {fmt}"
        )));
    }

    let per_plane = nb_samples as usize * bps as usize;
    let is_planar =
        unsafe { av_sample_fmt_is_planar(std::mem::transmute::<i32, AVSampleFormat>(fmt)) } != 0;

    // SAFETY: read-only copy from the planes the decoder just filled. The
    // frame is owned by this decoder and is not being mutated concurrently.
    unsafe {
        let mut out = Vec::with_capacity(per_plane * channels.max(1) as usize);
        if is_planar {
            for c in 0..channels as usize {
                let src = frame.data[c] as *const u8;
                if src.is_null() {
                    return Err(DecodeError::SurfaceExtract(format!(
                        "planar sample plane {c} is null"
                    )));
                }
                out.extend_from_slice(std::slice::from_raw_parts(src, per_plane));
            }
        } else {
            let src = frame.data[0] as *const u8;
            if src.is_null() {
                return Err(DecodeError::SurfaceExtract(
                    "packed sample plane is null".into(),
                ));
            }
            out.extend_from_slice(std::slice::from_raw_parts(
                src,
                per_plane * channels as usize,
            ));
        }
        Ok(out)
    }
}
