//! Demuxer wrapper: opens a container, probes streams, pumps packets.
//!
//! Wraps `AVFormatContext` from libavformat. Every packet read via
//! [`Demuxer::read_packet`] is an owned [`EncodedPacket`] that frees its
//! underlying `AVPacket` on drop.
//!
//! Without the `ffmpeg` feature every function returns
//! [`DecodeError::NotBuilt`]; with it they call into libavformat.

use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::{DecodeError, HwAccelKind};

// ── 0.6 metadata plumbing (docs/12-master-plan-0-6.md §2.5) ────────────────

/// Copy a possibly-null NUL-terminated FFmpeg string into an owned `String`.
///
/// Null → `None`. Non-UTF-8 bytes become U+FFFD rather than dropping the
/// value (container metadata is never dropped on encoding grounds).
#[cfg(feature = "ffmpeg")]
fn owned_cstr(ptr: *const std::ffi::c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees `ptr` is either null (checked above) or
    // a valid NUL-terminated string owned by FFmpeg or in static storage.
    unsafe {
        Some(
            std::ffi::CStr::from_ptr(ptr)
                .to_string_lossy()
                .into_owned(),
        )
    }
}

/// `avcodec_get_name` wrapper: null-safe, never panics.
#[cfg(feature = "ffmpeg")]
fn codec_name_of(codec_id: ffmpeg_sys_next::AVCodecID) -> Option<String> {
    // SAFETY: takes the id by value; returns a static string (documented as
    // never NULL, but we check anyway via `owned_cstr`).
    unsafe { owned_cstr(ffmpeg_sys_next::avcodec_get_name(codec_id) as *const std::ffi::c_char) }
}

/// Read `iformat->name` / `iformat->long_name`. Every pointer is null-checked.
#[cfg(feature = "ffmpeg")]
unsafe fn format_names(
    fmt_ctx: *const ffmpeg_sys_next::AVFormatContext,
) -> (Option<String>, Option<String>) {
    // SAFETY: the caller guarantees a valid non-null `fmt_ctx` (post-open).
    unsafe {
        let iformat = (*fmt_ctx).iformat;
        if iformat.is_null() {
            return (None, None);
        }
        (
            owned_cstr((*iformat).name as *const std::ffi::c_char),
            owned_cstr((*iformat).long_name as *const std::ffi::c_char),
        )
    }
}

/// Collect `fmt_ctx->metadata` with the canonical
/// `av_dict_get(m, "", prev, AV_DICT_IGNORE_SUFFIX)` iteration loop.
/// Never reads `AVDictionaryEntry` list pointers directly.
#[cfg(feature = "ffmpeg")]
unsafe fn format_tags(
    fmt_ctx: *const ffmpeg_sys_next::AVFormatContext,
) -> Vec<(String, String)> {
    use ffmpeg_sys_next::*;
    // SAFETY: the caller guarantees a valid non-null `fmt_ctx` (post-open).
    unsafe {
        let metadata = (*fmt_ctx).metadata;
        if metadata.is_null() {
            return Vec::new();
        }
        // Empty key + IGNORE_SUFFIX iterates every entry (FFmpeg idiom).
        let empty = std::ffi::CString::new("").expect("empty CString is infallible");
        let mut out = Vec::new();
        let mut prev: *const AVDictionaryEntry = std::ptr::null();
        loop {
            let entry = av_dict_get(metadata, empty.as_ptr(), prev, AV_DICT_IGNORE_SUFFIX);
            if entry.is_null() {
                break;
            }
            let key = owned_cstr((*entry).key as *const std::ffi::c_char);
            let value = owned_cstr((*entry).value as *const std::ffi::c_char);
            if let (Some(k), Some(v)) = (key, value) {
                out.push((k, v));
            }
            prev = entry as *const AVDictionaryEntry;
        }
        out
    }
}

// ── Stream metadata ─────────────────────────────────────────────────────────

/// Kind of a media track inside a container.
///
/// Mirrors mpv's audio/video/subtitle split (`STREAM_AUDIO`/`STREAM_VIDEO`/
/// `STREAM_SUB` in `demux/demux.h`; `add_new_streams` in
/// `demux/demux_lavf.c` leaves data/attachment streams without an `sh_stream`,
/// so they never become tracks). Decode-layer plumbing for a future
/// libmpv-parity `track-list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    /// Audio stream (`AVMEDIA_TYPE_AUDIO`).
    Audio,
    /// Video stream (`AVMEDIA_TYPE_VIDEO`).
    Video,
    /// Subtitle stream (`AVMEDIA_TYPE_SUBTITLE`).
    Subtitle,
}

/// A single chapter inside a container.
///
/// Mirrors mpv's `demux_chapter_t` (`demux/demux.h:159-165`: start `pts` in
/// seconds plus a `TITLE` tag) with both ends kept as microsecond timestamps.
/// Decode-layer plumbing for a future libmpv-parity `chapter-list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterEntry {
    /// Zero-based chapter index (mpv's `demuxer_id` in the `demux_lavf.c`
    /// fill loop).
    pub id: u32,
    /// Chapter title from the chapter metadata dict (`None` when the
    /// container sets none; mpv falls back to `""` at the property layer).
    pub title: Option<String>,
    /// Chapter start in microseconds from the start of the file.
    pub start_us: i64,
    /// Chapter end in microseconds from the start of the file.
    /// `i64::MIN` when FFmpeg reports `AV_NOPTS_VALUE` (passed through,
    /// never invented here).
    pub end_us: i64,
}

/// A single audio, video, or subtitle track inside a container.
///
/// Codec name comes from the same `avcodec_get_name` helper as
/// [`StreamInfo::codec_name`]; language comes from the stream `language` tag
/// via the same `av_dict_get` idiom as [`Demuxer::tags`]. Decode-layer
/// plumbing for a future libmpv-parity `track-list`.
#[derive(Debug, Clone)]
pub struct TrackEntry {
    /// FFmpeg stream index (stable id for future property wiring).
    pub index: u32,
    /// Whether this is an audio, video, or subtitle track.
    pub kind: TrackKind,
    /// Human-readable codec name from `avcodec_get_name` (e.g. `"h264"`).
    pub codec_name: Option<String>,
    /// Stream language from the `language` tag (`None` when absent or
    /// `"und"`, which mpv treats as no language — `demux_lavf.c:885-887`).
    pub language: Option<String>,
}

/// Sort chapters by start time, breaking ties by id.
///
/// Mirrors mpv `demux.c:chapter_compare` (sort by `pts`, ties by
/// `original_index`). Pure-Rust seam so the order is unit-testable without
/// FFmpeg; the `format_chapters` fill calls it after collecting.
#[cfg_attr(not(feature = "ffmpeg"), allow(dead_code))]
fn sort_chapters(chapters: &mut [ChapterEntry]) {
    chapters.sort_by_key(|c| (c.start_us, c.id));
}

/// Read the stream `language` tag (`st->metadata`), mirroring mpv
/// `demux_lavf.c:885-887` (`av_dict_get(st->metadata, "language", ...)`
/// with `"und"` dropped). Never reads `AVDictionaryEntry` list pointers
/// directly.
#[cfg(feature = "ffmpeg")]
unsafe fn stream_language(st: *const ffmpeg_sys_next::AVStream) -> Option<String> {
    use ffmpeg_sys_next::*;
    // SAFETY: the caller guarantees a valid non-null stream pointer
    // (post-open, within `nb_streams` bounds).
    unsafe {
        let metadata = (*st).metadata;
        if metadata.is_null() {
            return None;
        }
        let key = CString::new("language").expect("static key is infallible");
        let entry = av_dict_get(metadata, key.as_ptr(), std::ptr::null(), 0);
        if entry.is_null() {
            return None;
        }
        match owned_cstr((*entry).value as *const std::ffi::c_char) {
            Some(lang) if lang != "und" => Some(lang),
            _ => None,
        }
    }
}

/// Collect `fmt_ctx->chapters`, mirroring mpv `demux_lavf.c:1584-1590`
/// (title via `av_dict_get(c->metadata, "title", NULL, 0)`, start rescaled
/// from the chapter time base). Ends are rescaled the same way; the chapter
/// title is the only tag surfaced (mpv moves the whole dict into chapter
/// metadata — a later agent can add the rest). Never reads
/// `AVDictionaryEntry` list pointers directly.
#[cfg(feature = "ffmpeg")]
unsafe fn format_chapters(
    fmt_ctx: *const ffmpeg_sys_next::AVFormatContext,
) -> Vec<ChapterEntry> {
    use ffmpeg_sys_next::*;
    // SAFETY: the caller guarantees a valid non-null `fmt_ctx` (post-open).
    unsafe {
        let nb = (*fmt_ctx).nb_chapters as usize;
        let list = (*fmt_ctx).chapters;
        if nb == 0 || list.is_null() {
            return Vec::new();
        }
        let title_key = CString::new("title").expect("static key is infallible");
        let us_q = AVRational {
            num: 1,
            den: 1_000_000,
        };
        let mut out = Vec::with_capacity(nb);
        for i in 0..nb {
            let c = *list.add(i);
            if c.is_null() {
                continue;
            }
            let title = if (*c).metadata.is_null() {
                None
            } else {
                let entry = av_dict_get((*c).metadata, title_key.as_ptr(), std::ptr::null(), 0);
                if entry.is_null() {
                    None
                } else {
                    owned_cstr((*entry).value as *const std::ffi::c_char)
                }
            };
            out.push(ChapterEntry {
                id: i as u32,
                title,
                start_us: av_rescale_q((*c).start, (*c).time_base, us_q),
                end_us: av_rescale_q((*c).end, (*c).time_base, us_q),
            });
        }
        sort_chapters(&mut out);
        out
    }
}

/// Information about a single stream inside a container.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    /// FFmpeg stream index.
    pub index: u32,
    /// `true` for video, `false` for audio/subtitle/data.
    pub is_video: bool,
    /// Codec ID (`AV_CODEC_ID_*` value as u32).
    pub codec_id: u32,
    /// Human-readable codec name from `avcodec_get_name` (e.g. `"h264"`).
    ///
    /// `None` only if FFmpeg reports a null name (documented as impossible,
    /// checked anyway). Decode-layer plumbing for 0.6 (`media-title`/`format`/
    /// `video-codec`/`audio-codec` properties read from this data).
    pub codec_name: Option<String>,
    /// Pixel width of the video frame (0 for non-video streams).
    pub width: u32,
    /// Pixel height of the video frame (0 for non-video streams).
    pub height: u32,
    /// Sample rate in Hz for audio streams (0 for non-audio streams).
    pub sample_rate: u32,
    /// Number of channels for audio streams (0 for non-audio streams).
    pub channels: u32,
    /// Duration in microseconds, if the container reports it.
    pub duration_us: Option<i64>,
    /// Frames-per-second, numerator. 0/0 means unknown.
    pub fps_num: u32,
    /// Frames-per-second, denominator. 0/0 means unknown.
    pub fps_den: u32,
}

// ── Demuxer ─────────────────────────────────────────────────────────────────

/// Opened media container ready for packet demuxing.
///
/// Wraps an `AVFormatContext *`. Calling [`drop`] closes the input via
/// `avformat_close_input`.
///
/// # Interruptibility
///
/// The `interrupt` flag is installed as an `AVIOInterruptCB` on the format
/// context. When the flag is set (on shutdown) FFmpeg aborts blocking I/O
/// (`av_read_frame`, `avformat_seek_file`) with `AVERROR_EXIT`, which surfaces
/// as [`DecodeError::Interrupted`]. This mirrors mpv, which installs the same
/// mechanism so a stalled source can never hang the teardown path.
pub struct Demuxer {
    path: String,
    streams: Vec<StreamInfo>,
    /// Short container name(s) from `AVFormatContext.iformat->name`
    /// (e.g. `"mov,mp4,m4a,3gp,3g2,mj2"`). `None` if unavailable.
    /// Decode-layer plumbing for the 0.6 `format` property.
    format_name: Option<String>,
    /// Human-readable container name from `iformat->long_name`. `None` if
    /// unavailable.
    long_format_name: Option<String>,
    /// Container-level metadata (`AVFormatContext.metadata`) in dict order.
    /// Decode-layer plumbing for the 0.6 `media-title` property (which reads
    /// the `title` tag, falling back to filename — fallback lives in 0.6).
    tags: Vec<(String, String)>,
    /// Chapters (`AVFormatContext.chapters`) in start-time order. Empty when
    /// the container carries none. Decode-layer plumbing for a future
    /// libmpv-parity `chapter-list`.
    chapters: Vec<ChapterEntry>,
    /// Audio/video/subtitle tracks in stream-index order (data and attachment
    /// streams skipped, mirroring mpv). Decode-layer plumbing for a future
    /// libmpv-parity `track-list`.
    tracks: Vec<TrackEntry>,
    /// Cancellation flag checked by the FFmpeg interrupt callback. Shared with
    /// the session so `shutdown()` can unblock a decode thread stuck in I/O.
    interrupt: Arc<AtomicBool>,

    #[cfg(feature = "ffmpeg")]
    fmt_ctx: *mut ffmpeg_sys_next::AVFormatContext,
}

/// FFmpeg `AVIOInterruptCB` callback: return non-zero to abort blocking I/O.
///
/// `opaque` points to the `AtomicBool` held by the `Demuxer` (via
/// `Arc::as_ptr`); it is valid for the demuxer's lifetime and only read here.
unsafe extern "C" fn interrupt_cb(opaque: *mut std::ffi::c_void) -> std::os::raw::c_int {
    if opaque.is_null() {
        return 0;
    }
    let flag = opaque as *const AtomicBool;
    if unsafe { (*flag).load(Ordering::Acquire) } {
        1 // abort
    } else {
        0 // continue
    }
}

// SAFETY: `AVFormatContext` is not thread-safe for concurrent reads+writes, but
// we hold the only reference and never share it. `Demuxer` is `Send` so it can
// be moved to a decode thread.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for Demuxer {}

impl Drop for Demuxer {
    fn drop(&mut self) {
        #[cfg(feature = "ffmpeg")]
        // SAFETY: fmt_ctx was allocated by avformat_open_input (or is null on
        // error paths); avformat_close_input sets the pointer to null.
        unsafe {
            if !self.fmt_ctx.is_null() {
                ffmpeg_sys_next::avformat_close_input(&mut self.fmt_ctx);
            }
        }
        // `interrupt` is read through the raw `Arc::as_ptr` passed to the
        // AVIOInterruptCB, so Rust sees no direct read. Its only job is to keep
        // the shared flag alive until fmt_ctx is closed above — which runs
        // before this field drops (fields drop after Drop::drop). Keep the
        // ordering explicit and the field referenced.
        let _ = &self.interrupt;
    }
}

impl Demuxer {
    /// Open a media file at `path` and probe stream information.
    ///
    /// `interrupt` is a shared cancellation flag installed as an
    /// `AVIOInterruptCB`; set it to abort blocking demux I/O.
    ///
    /// `hw_accel` is informational at this stage (used to set options on the
    /// format context in future) but does not affect what streams are opened.
    pub fn open(
        path: &str,
        _hw_accel: HwAccelKind,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (path, interrupt);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            use ffmpeg_sys_next::*;

            let c_path = CString::new(path).map_err(|_| DecodeError::OpenFailed {
                path: path.to_owned(),
                code: -1,
            })?;

            let mut fmt_ctx: *mut AVFormatContext = std::ptr::null_mut();

            // SAFETY: all pointers are either null (let FFmpeg choose defaults)
            // or freshly allocated; avformat_open_input frees fmt_ctx on error.
            let ret = unsafe {
                avformat_open_input(
                    &mut fmt_ctx,
                    c_path.as_ptr(),
                    std::ptr::null_mut(), // auto-detect format
                    std::ptr::null_mut(), // no extra options
                )
            };
            if ret < 0 {
                return Err(DecodeError::OpenFailed {
                    path: path.to_owned(),
                    code: ret,
                });
            }

            // Install the interrupt callback BEFORE any blocking I/O. The
            // `opaque` pointer comes from `Arc::as_ptr` and stays valid while
            // the Demuxer (which owns a strong ref) is alive; the demuxer's
            // Drop closes fmt_ctx before the Arc field is dropped.
            unsafe {
                (*fmt_ctx).interrupt_callback = AVIOInterruptCB {
                    callback: Some(interrupt_cb),
                    opaque: Arc::as_ptr(&interrupt) as *const AtomicBool as *mut std::ffi::c_void,
                };
            }

            // SAFETY: fmt_ctx is valid and non-null after avformat_open_input succeeded.
            let ret = unsafe { avformat_find_stream_info(fmt_ctx, std::ptr::null_mut()) };
            if ret < 0 {
                // SAFETY: avformat_close_input sets the pointer to null.
                unsafe { avformat_close_input(&mut fmt_ctx) };
                return Err(DecodeError::OpenFailed {
                    path: path.to_owned(),
                    code: ret,
                });
            }

            // Collect per-stream metadata + the libmpv-parity track list.
            // SAFETY: fmt_ctx is valid; nb_streams is within bounds of streams[].
            let (streams, tracks) = unsafe {
                let nb = (*fmt_ctx).nb_streams as usize;
                let mut out = Vec::with_capacity(nb);
                let mut tracks = Vec::new();
                for i in 0..nb {
                    let st = *(*fmt_ctx).streams.add(i);
                    let par = (*st).codecpar;
                    let is_video = (*par).codec_type == AVMediaType::AVMEDIA_TYPE_VIDEO;

                    let duration_us = if (*st).duration != AV_NOPTS_VALUE {
                        let tb = (*st).time_base;
                        let us = av_rescale_q(
                            (*st).duration,
                            tb,
                            AVRational {
                                num: 1,
                                den: 1_000_000,
                            },
                        );
                        Some(us)
                    } else {
                        None
                    };

                    out.push(StreamInfo {
                        index: (*st).index as u32,
                        is_video,
                        codec_id: (*par).codec_id as u32,
                        codec_name: codec_name_of((*par).codec_id),
                        width: if is_video { (*par).width as u32 } else { 0 },
                        height: if is_video { (*par).height as u32 } else { 0 },
                        sample_rate: if !is_video { (*par).sample_rate.max(0) as u32 } else { 0 },
                        channels: if !is_video { (*par).ch_layout.nb_channels.max(0) as u32 } else { 0 },
                        duration_us,
                        fps_num: (*st).avg_frame_rate.num as u32,
                        fps_den: (*st).avg_frame_rate.den as u32,
                    });

                    // Track list: audio/video/subtitle streams only. Data and
                    // attachment streams are skipped, mirroring mpv
                    // `add_new_streams` (`default: ;` leaves `sh` NULL).
                    let kind = match (*par).codec_type {
                        AVMediaType::AVMEDIA_TYPE_AUDIO => Some(TrackKind::Audio),
                        AVMediaType::AVMEDIA_TYPE_VIDEO => Some(TrackKind::Video),
                        AVMediaType::AVMEDIA_TYPE_SUBTITLE => Some(TrackKind::Subtitle),
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        tracks.push(TrackEntry {
                            index: (*st).index as u32,
                            kind,
                            codec_name: codec_name_of((*par).codec_id),
                            language: stream_language(st),
                        });
                    }
                }
                (out, tracks)
            };

            // Container name + tags (§2.5 plumbing for the 0.6 readers).
            // SAFETY: fmt_ctx is valid and non-null (open + stream-info both
            // succeeded); the helpers only read from it.
            let (format_name, long_format_name) = unsafe { format_names(fmt_ctx) };
            let tags = unsafe { format_tags(fmt_ctx) };
            let chapters = unsafe { format_chapters(fmt_ctx) };

            Ok(Demuxer {
                path: path.to_owned(),
                streams,
                format_name,
                long_format_name,
                tags,
                chapters,
                tracks,
                interrupt,
                fmt_ctx,
            })
        }
    }

    /// The streams found inside the container.
    pub fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    /// The path this demuxer was opened from.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Short container format name(s) (`iformat->name`, e.g.
    /// `"mov,mp4,m4a,3gp,3g2,mj2"`), if the container reports one.
    pub fn format_name(&self) -> Option<&str> {
        self.format_name.as_deref()
    }

    /// Long human-readable container format name (`iformat->long_name`),
    /// if the container reports one.
    pub fn long_format_name(&self) -> Option<&str> {
        self.long_format_name.as_deref()
    }

    /// Container-level metadata tags (`fmt_ctx->metadata`) in dict order.
    pub fn tags(&self) -> &[(String, String)] {
        &self.tags
    }

    /// Chapters in start-time order (ties broken by id). Empty when the
    /// container carries no chapters.
    pub fn chapters(&self) -> &[ChapterEntry] {
        &self.chapters
    }

    /// Audio/video/subtitle tracks in stream-index order. Data and attachment
    /// streams are not tracks (mirroring mpv) and never appear here.
    pub fn tracks(&self) -> &[TrackEntry] {
        &self.tracks
    }

    /// Index of the first video stream, if one exists.
    pub fn best_video_stream(&self) -> Option<usize> {
        self.streams.iter().position(|s| s.is_video)
    }

    /// Raw pointer to the underlying `AVFormatContext`.
    ///
    /// Only available with the `ffmpeg` feature. The pointer is valid until
    /// this `Demuxer` is dropped.
    #[cfg(feature = "ffmpeg")]
    pub(crate) fn as_ptr(&self) -> *mut ffmpeg_sys_next::AVFormatContext {
        self.fmt_ctx
    }

    /// Read the next packet from the container.
    ///
    /// Returns `Ok(None)` at end-of-file. The returned [`EncodedPacket`]
    /// owns its `AVPacket` and frees it on drop.
    pub fn read_packet(&mut self) -> Result<Option<EncodedPacket>, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        return Err(DecodeError::NotBuilt);

        #[cfg(feature = "ffmpeg")]
        // SAFETY: fmt_ctx is valid; av_packet_alloc returns a valid pointer or
        // null on OOM.
        unsafe {
            use ffmpeg_sys_next::*;

            let pkt = av_packet_alloc();
            if pkt.is_null() {
                return Err(DecodeError::OpenFailed {
                    path: self.path.clone(),
                    code: -12, // ENOMEM
                });
            }

            let ret = av_read_frame(self.fmt_ctx, pkt);
            if ret < 0 {
                // SAFETY: pkt was allocated by av_packet_alloc; av_packet_free
                // takes *mut *mut AVPacket.
                let mut p = pkt;
                av_packet_free(&mut p);

                if ret == AVERROR_EOF {
                    return Ok(None); // clean EOF
                }
                if ret == AVERROR_EXIT {
                    // Interrupt callback fired (shutdown). Signal a clean
                    // stop rather than a decode error.
                    return Err(DecodeError::Interrupted);
                }
                return Err(DecodeError::OpenFailed {
                    path: self.path.clone(),
                    code: ret,
                });
            }

            Ok(Some(EncodedPacket {
                stream_index: (*pkt).stream_index as u32,
                pts_tb: (*pkt).pts,
                dts_tb: (*pkt).dts,
                duration_tb: (*pkt).duration,
                av_packet_ptr: pkt as *mut std::ffi::c_void,
            }))
        }
    }

    /// Seek to `target_us` microseconds from the start (best-effort, will snap
    /// to the nearest keyframe in the requested direction).
    pub fn seek(&mut self, target_us: i64) -> Result<(), DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        return Err(DecodeError::NotBuilt);

        #[cfg(feature = "ffmpeg")]
        {
            use ffmpeg_sys_next::*;

            // Seek in the default stream (-1 = let FFmpeg pick the best stream).
            // min_ts/max_ts bracket the request. Non-forward seeks snap to the
            // nearest preceding keyframe, mirroring mpv's demux_lavf.c:1827-1828
            // (`if (!(flags & SEEK_FORWARD)) avsflags = AVSEEK_FLAG_BACKWARD;`).
            let mut ret = unsafe {
                avformat_seek_file(
                    self.fmt_ctx,
                    -1,
                    i64::MIN,
                    target_us,
                    target_us,
                    AVSEEK_FLAG_BACKWARD,
                )
            };
            if ret == AVERROR_EXIT {
                // Interrupt callback fired (shutdown).
                return Err(DecodeError::Interrupted);
            }
            if ret < 0 {
                // mpv demux_lavf.c:1877-1883: when a BACKWARD seek fails (e.g.
                // before the beginning of the file), retry without the flag.
                ret = unsafe {
                    avformat_seek_file(self.fmt_ctx, -1, i64::MIN, target_us, target_us, 0)
                };
                if ret == AVERROR_EXIT {
                    return Err(DecodeError::Interrupted);
                }
                if ret < 0 {
                    return Err(DecodeError::OpenFailed {
                        path: self.path.clone(),
                        code: ret,
                    });
                }
            }
            Ok(())
        }
    }
}

// ── EncodedPacket ────────────────────────────────────────────────────────────

/// A single encoded packet from the container.
///
/// Owns an `AVPacket *` that is freed via `av_packet_free` on drop.
#[derive(Debug)]
pub struct EncodedPacket {
    /// FFmpeg stream index.
    pub stream_index: u32,
    /// PTS in the stream's `AVStream::time_base`.
    pub pts_tb: i64,
    /// DTS in the stream's `AVStream::time_base`.
    pub dts_tb: i64,
    /// Duration in the stream's `AVStream::time_base`.
    pub duration_tb: i64,

    /// Owned pointer to the raw `AVPacket`. Only non-null with the `ffmpeg`
    /// feature. Do not use this pointer outside of `engine-decode` internals.
    #[cfg(feature = "ffmpeg")]
    pub(crate) av_packet_ptr: *mut std::ffi::c_void,
}

// SAFETY: av_packet_free is the only operation performed on the pointer in
// Drop, and that is safe to call from any thread that owns the packet.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for EncodedPacket {}

impl Drop for EncodedPacket {
    fn drop(&mut self) {
        #[cfg(feature = "ffmpeg")]
        // SAFETY: av_packet_ptr was allocated by av_packet_alloc in
        // Demuxer::read_packet. We own it exclusively (no cloning).
        unsafe {
            if !self.av_packet_ptr.is_null() {
                let mut p = self.av_packet_ptr as *mut ffmpeg_sys_next::AVPacket;
                ffmpeg_sys_next::av_packet_free(&mut p);
                self.av_packet_ptr = std::ptr::null_mut();
            }
        }
    }
}

// ── Unit tests (pure Rust: no FFmpeg, no fixtures) ───────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter(id: u32, title: Option<&str>, start_us: i64, end_us: i64) -> ChapterEntry {
        ChapterEntry {
            id,
            title: title.map(str::to_owned),
            start_us,
            end_us,
        }
    }

    #[test]
    fn chapter_entry_carries_id_title_and_range() {
        let c = chapter(3, Some("Intro"), 0, 500_000);
        assert_eq!(c.id, 3);
        assert_eq!(c.title.as_deref(), Some("Intro"));
        assert_eq!((c.start_us, c.end_us), (0, 500_000));
        // Clone + Eq so FFI layers can snapshot and compare lists.
        assert_eq!(c.clone(), c);
        // Untitled chapters (mpv's `""` fallback) are `None` at this layer.
        assert_eq!(chapter(0, None, 0, 0).title, None);
    }

    #[test]
    fn track_kinds_cover_audio_video_sub() {
        let kinds = [TrackKind::Audio, TrackKind::Video, TrackKind::Subtitle];
        assert_eq!(kinds.len(), 3);
        // Copy + Eq + Hash so track lists can be snapshotted by value.
        let (a, b) = (TrackKind::Audio, TrackKind::Audio);
        assert_eq!(a, b);
        assert_ne!(TrackKind::Audio, TrackKind::Video);
        assert_ne!(TrackKind::Video, TrackKind::Subtitle);
        let t = TrackEntry {
            index: 1,
            kind: TrackKind::Audio,
            codec_name: Some("aac".to_owned()),
            language: Some("eng".to_owned()),
        };
        assert_eq!(t.index, 1);
        assert_eq!(t.codec_name.as_deref(), Some("aac"));
        assert_eq!(t.language.as_deref(), Some("eng"));
        assert_eq!(t.clone().kind, TrackKind::Audio);
    }

    #[test]
    fn sort_chapters_orders_by_start_then_id() {
        let mut v = vec![
            chapter(1, Some("b"), 500_000, 1_000_000),
            chapter(0, None, 0, 500_000),
            chapter(2, Some("c"), 500_000, 700_000),
        ];
        sort_chapters(&mut v);
        assert_eq!(
            v.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![0, 1, 2],
            "start order first, id breaks ties (mpv chapter_compare)"
        );
    }

    #[test]
    fn sort_chapters_empty_and_singleton_are_noops() {
        let mut empty: Vec<ChapterEntry> = Vec::new();
        sort_chapters(&mut empty);
        assert!(empty.is_empty());
        let mut one = vec![chapter(7, None, 42, 43)];
        sort_chapters(&mut one);
        assert_eq!(one[0].id, 7);
    }
}
