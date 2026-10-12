//! Subtitle decoder: libavcodec subtitle packets into PTS-tagged events.
//!
//! The decode-side half of the subtitle pipeline (`docs/10-subtitle-design.md`
//! §3, §5): opens the container's first subtitle stream, runs subtitle packets
//! through libavcodec's subtitle API, and returns owned, timestamped events.
//! Text payloads (`SRT`/`ASS`/…) become `AssText`-shaped strings for the libass
//! path; bitmap payloads (`PGS`/`DVB`/…) become premultiplied-BGRA rectangles
//! that blit directly. Ownership, threading, and the render-side handoff are
//! fixed by the FEED SPEC below.
//!
//! # Oracle mapping (mpv as reference, own words throughout)
//!
//! * Packet feed: `sub/dec_sub.c:345` (`sub_read_packets` — PTS-tagged packets
//!   are buffered, never wall-clock-paced). This decoder mirrors that shape:
//!   [`SubtitleDecoder::decode_one_event`] pulls demuxer packets in a loop and
//!   returns one displayable event per decodable packet.
//! * Codec dispatch: `sub/dec_sub.c:197` (`sub_create` requires a `STREAM_SUB`
//!   track). [`SubtitleDecoder::open`] likewise requires a subtitle track,
//!   using the demuxer's already-classified track list.
//! * Bitmap path: `sub/sd_lavc.c:375` (`decode` — one `avcodec_decode_subtitle2`
//!   call per packet, `got_sub == 0` or `res < 0` drops the packet) and
//!   `sub/sd_lavc.c:181` (`convert_pal` — straight-alpha palette to
//!   premultiplied BGRA, `c * a / 255` per channel). [`expand_paletted_rect`]
//!   is that conversion as a pure function.
//! * Timestamp path: `sub/sd_lavc.c:395` (`decode` — `sub.pts`, in `AV_TIME_BASE`
//!   units, wins over the packet PTS; `start += start_display_time`,
//!   `end = base + end_display_time` only when the end is ordered and bounded;
//!   a packet with valid timing but zero rects only ends the previous display).
//!   [`resolve_event_timing`] is that rule as a pure function.
//! * Seek reset: `sub/sd.h:44` (`reset` vtable entry — the decoder state is
//!   dropped on seek). [`SubtitleDecoder::seek`] mirrors the sibling audio and
//!   video seeks: demuxer seek plus `avcodec_flush_buffers`.
//! * Cleanup: `sub/sd_lavc.c:163` (`avsubtitle_free` on teardown). Every
//!   converted `AVSubtitle` is freed immediately after its bytes are copied
//!   out, and the codec context is freed in `Drop`.
//!
//! # Deliberate divergences from mpv
//!
//! * Events are self-terminating (`start_us`/`end_us` on every event), so the
//!   zero-rect end-of-display packet is consumed internally instead of
//!   updating a previous event's end time.
//! * Unknown start time drops the packet (mpv warns and continues feeding a
//!   stateful renderer; this pull API has no renderer to warn into, and the
//!   render-side carrier rejects timeless events).
//! * `forced`-flag filtering is a selection-layer concern (like track
//!   selection); all rects are decoded.
//! * Full text-to-ASS conversion (`sub/lavc_conv.c`) is future work: `TEXT`
//!   rects ship as plain strings, `ASS` rects ship as dialogue lines, which
//!   is exactly what the render-side `AssText` variant documents.
//!
//! # FEED SPEC (coordinator → `ffi/src/playback.rs`; spec-only, Agent 1's file)
//!
//! ```text
//! OWNER:  the decode thread owns one `SubtitleDecoder` (it is `Send`, like
//!         `AudioDecoder`/`VideoDecoder`; never shared across threads).
//! OPEN:   after the container probe, when `demuxer.tracks()` holds a
//!         `TrackKind::Subtitle` entry:
//!             let mut subs = SubtitleDecoder::open(path, interrupt.clone())?;
//!         No subtitle track → skip this entirely (video plays unaffected).
//! PUMP:   in the existing decode-thread loop, alongside the video/audio
//!         pumps, call `subs.decode_one_event()`.
//!         - `Ok(Some(ev))` → build the render event field-for-field and push:
//!               render::SubtitleEvent {
//!                   start_pts_us: ev.start_us,
//!                   end_pts_us:   ev.end_us,
//!                   kind: match ev.payload {
//!                       DecodedSubtitlePayload::Text(s) =>
//!                           render::SubtitleEventKind::AssText(s),
//!                       DecodedSubtitlePayload::Bitmap(b) =>
//!                           render::SubtitleEventKind::Bitmap(
//!                               render::SubtitleBitmap {
//!                                   x: b.x, y: b.y, w: b.w, h: b.h, bgra: b.bgra,
//!                               }),
//!                   },
//!               }
//!           then `renderer.push_event(event)` on the render-thread renderer
//!           (`render/src/subtitle.rs:333`: bounded at 256, oldest dropped,
//!           invalid ignored — decode never blocks on backpressure).
//!         - `Ok(None)` → subtitle EOF: drop `subs`, keep the renderer (already
//!           queued events still display; rendering is PTS-driven).
//!         - `Err(SubtitleError::Decode(DecodeError::Interrupted))` → shutdown:
//!           exit the loop like the other pumps.
//!         - Any other `Err` → log once, drop `subs`, continue video/audio.
//!           Subtitles are best-effort; they must never stall the session.
//! THREAD: decode thread decodes and pushes; the render thread owns the
//!         renderer (`set_frame_size` / `render_at_pts` / `changed` gate,
//!         `render/src/subtitle.rs:322`). Events are fully owned (`String`,
//!         `Vec<u8>`) and cross threads by value. No pacing: push on decode,
//!         render at the presented frame's PTS.
//! SEEK:   on user seek to `t`: `subs.seek(t)` on the decode thread (demuxer
//!         seek + codec flush, same call as the video/audio seeks), then
//!         `renderer.seek(t)` on the render thread (drops ended events,
//!         forces re-render, `render/src/subtitle.rs:365`). No separate
//!         subtitle seek path exists — rendering stays PTS-driven.
//! EOF:    `decode_one_event` returns `None` at container EOF (subtitle
//!         decoders have no async flush queue, unlike audio/video, so no
//!         NULL-packet drain is needed).
//! ```
//!
//! # Layering note
//!
//! The event types here ([`DecodedSubtitle`], [`DecodedSubtitlePayload`],
//! [`DecodedBitmap`]) are field-identical to `engine-render`'s `SubtitleEvent`
//! family by construction, but they are *not* the same types: `engine-render`
//! already depends on `engine-decode` (`render/Cargo.toml:23`), so this crate
//! cannot name render types without a dependency cycle. The 1:1 mapping lives
//! at the `ffi` call site per the FEED SPEC above (that crate sees both).
//! Unifying both families in `engine-core` is proposed as follow-up work.

use crate::{demux::Demuxer, DecodeError};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use thiserror::Error;

#[cfg(feature = "ffmpeg")]
use crate::demux::EncodedPacket;
#[cfg(feature = "ffmpeg")]
use std::ffi::CStr;

// ── Limits ───────────────────────────────────────────────────────────────────

/// Cap on one composited bitmap canvas, in bytes (16× a 1080p BGRA frame).
/// Hostile subtitle files must fail closed, never over-allocate.
pub const MAX_BITMAP_BYTES: usize = 64 * 1024 * 1024;

/// Microsecond rational used to rescale stream timestamps (`AVRational{1,1e6}`).
#[cfg(feature = "ffmpeg")]
const US_Q: ffmpeg_sys_next::AVRational = ffmpeg_sys_next::AVRational {
    num: 1,
    den: 1_000_000,
};

// ── SubtitleError ────────────────────────────────────────────────────────────

/// Subtitle-decode errors.
///
/// `DecodeError` could not be reused directly: its stream-missing variants are
/// audio/video-specific and `decode/src/lib.rs` is frozen to a one-line module
/// declaration this wave, so no variant could be added there. The inner
/// [`DecodeError`] (I/O, interrupt, receive failures) travels transparently.
#[derive(Debug, Error)]
pub enum SubtitleError {
    /// The container holds no subtitle stream.
    #[error("no subtitle stream in '{path}'")]
    NoSubtitleStream {
        /// Path passed to [`SubtitleDecoder::open`].
        path: String,
    },

    /// The subtitle codec exists but could not be opened.
    #[error("subtitle decoder init failed: {0}")]
    Init(String),

    /// Demux, interrupt, or FFmpeg plumbing failure from the shared layer.
    #[error("{0}")]
    Decode(#[from] DecodeError),
}

// ── Decode-side events (field-identical to the render carrier by design) ─────

/// One decoded bitmap rectangle: premultiplied BGRA bytes, tight stride.
///
/// Field-identical to `engine-render`'s `SubtitleBitmap` (see the layering
/// note above); the FEED SPEC maps it 1:1 at the `ffi` call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedBitmap {
    /// Left offset in frame pixels (may be negative; the renderer clips).
    pub x: i32,
    /// Top offset in frame pixels (may be negative; the renderer clips).
    pub y: i32,
    /// Rectangle width in pixels.
    pub w: u32,
    /// Rectangle height in pixels.
    pub h: u32,
    /// `w * h * 4` premultiplied BGRA bytes, row-major, tight stride.
    pub bgra: Vec<u8>,
}

impl DecodedBitmap {
    /// True when the rectangle can ever display (mirrors the render-side
    /// `SubtitleEvent::is_valid` bitmap arm).
    pub fn is_valid(&self) -> bool {
        self.w > 0
            && self.h > 0
            && self.bgra.len() == self.w as usize * self.h as usize * 4
    }
}

/// Decoded subtitle payload: text for the libass path, bitmap for blit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedSubtitlePayload {
    /// Text subtitle (`SRT` plain text or one/more `ASS` dialogue lines).
    Text(String),
    /// Bitmap subtitle: composited union canvas of the packet's rects.
    Bitmap(DecodedBitmap),
}

/// One displayable subtitle event produced by the decode thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSubtitle {
    /// First PTS (µs) at which the event is visible (inclusive).
    pub start_us: i64,
    /// First PTS (µs) at which the event is gone (exclusive).
    pub end_us: i64,
    /// Text or bitmap payload.
    pub payload: DecodedSubtitlePayload,
}

impl DecodedSubtitle {
    /// True when the event covers `pts_us` (`start <= pts < end`).
    pub fn is_active_at(&self, pts_us: i64) -> bool {
        pts_us >= self.start_us && pts_us < self.end_us
    }

    /// True when the event can ever display (mirrors the render-side
    /// `SubtitleEvent::is_valid`: positive duration; bitmaps additionally
    /// need matching dimensions).
    pub fn is_valid(&self) -> bool {
        if self.end_us <= self.start_us {
            return false;
        }
        match &self.payload {
            DecodedSubtitlePayload::Text(_) => true,
            DecodedSubtitlePayload::Bitmap(b) => b.is_valid(),
        }
    }
}

// ── Pure helpers (no FFmpeg: unit-testable in any build) ─────────────────────

/// Resolve an event's `(start_us, end_us)` from decoder timing.
///
/// * `base_pts_us` — `sub.pts` (already µs: `AV_TIME_BASE == 1_000_000`) when
///   the decoder set it, else the packet PTS rescaled from the stream time
///   base (`None` when both are unknown).
/// * `start_display_ms` / `end_display_ms` — the `AVSubtitle` display offsets,
///   relative to the base in milliseconds.
/// * `packet_end_us` — packet PTS plus packet duration, for decoders that
///   leave `end_display_time` unset.
///
/// Returns `None` when no displayable range exists: unknown base, or an end
/// that does not order after the start (the `UINT32_MAX` "unknown end"
/// sentinel and inverted ranges both land here). Mirrors mpv
/// `sub/sd_lavc.c:395` (`decode` PTS rule) as a total function.
pub fn resolve_event_timing(
    base_pts_us: Option<i64>,
    start_display_ms: u32,
    end_display_ms: u32,
    packet_end_us: Option<i64>,
) -> Option<(i64, i64)> {
    let base = base_pts_us?;
    let start = base.saturating_add(start_display_ms as i64 * 1_000);
    let end = if end_display_ms > start_display_ms && end_display_ms != u32::MAX {
        Some(base.saturating_add(end_display_ms as i64 * 1_000))
    } else {
        packet_end_us
    }?;
    if end <= start {
        return None;
    }
    Some((start, end))
}

/// Pick the text payload from one packet's rect lines.
///
/// `ASS` dialogue lines win (they carry styling the plain text lacks); plain
/// `TEXT` lines are the fallback. Returns `None` when both join empty — the
/// caller drops the packet (an empty string would otherwise render as a
/// placeholder band downstream while displaying nothing).
pub fn pick_text_payload(ass_lines: &[String], plain_lines: &[String]) -> Option<String> {
    let joined = ass_lines.join("\n");
    if !joined.is_empty() {
        return Some(joined);
    }
    let joined = plain_lines.join("\n");
    if !joined.is_empty() {
        return Some(joined);
    }
    None
}

/// Expand one paletted bitmap rect to premultiplied BGRA.
///
/// * `indices` holds `height` rows of `index_stride` bytes (only the first
///   `width` bytes per row are pixels; FFmpeg strides may pad).
/// * `palette_rgba` holds `nb_colors * 4` flat RGBA bytes (`data[1]` order:
///   R, G, B, A per entry).
///
/// Each pixel becomes premultiplied BGRA (`c * a / 255`, mpv
/// `sub/sd_lavc.c:181` `convert_pal`). An index at or above `nb_colors`
/// (hostile file) paints transparent instead of reading out of bounds.
/// Returns `None` on any dimension, stride, or size violation (fail closed).
pub fn expand_paletted_rect(
    width: u32,
    height: u32,
    indices: &[u8],
    index_stride: usize,
    palette_rgba: &[u8],
    nb_colors: usize,
) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    if nb_colors == 0 || nb_colors > 256 {
        return None;
    }
    if palette_rgba.len() < nb_colors * 4 {
        return None;
    }
    if index_stride < width as usize {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let last_row = (h - 1)
        .checked_mul(index_stride)?
        .checked_add(w)?;
    if indices.len() < last_row {
        return None;
    }
    let total = w.checked_mul(h)?.checked_mul(4)?;
    if total > MAX_BITMAP_BYTES {
        return None;
    }
    let mut out = vec![0u8; total];
    for y in 0..h {
        for x in 0..w {
            let idx = indices[y * index_stride + x] as usize;
            let dst = (y * w + x) * 4;
            if idx >= nb_colors {
                continue; // hostile index: leave transparent
            }
            let p = idx * 4;
            let r = palette_rgba[p] as u32;
            let g = palette_rgba[p + 1] as u32;
            let b = palette_rgba[p + 2] as u32;
            let a = palette_rgba[p + 3] as u32;
            out[dst] = (b * a / 255) as u8;
            out[dst + 1] = (g * a / 255) as u8;
            out[dst + 2] = (r * a / 255) as u8;
            out[dst + 3] = a as u8;
        }
    }
    Some(out)
}

/// Composite several bitmap rects onto their union-bounding-box canvas.
///
/// One packet may carry several `AVSubtitleRect`s that display together (mpv
/// packs the set in `sub/sd_lavc.c:205` `read_sub_bitmaps`); the render-side
/// carrier holds a single rectangle per event, so the union canvas is the
/// faithful single-event form. Later rects paint over earlier ones. Origins
/// may be negative — the canvas origin is the minimum corner and the event
/// keeps it, since the renderer clips. Returns `None` for empty input, for
/// all-invalid input, or when the canvas would exceed [`MAX_BITMAP_BYTES`].
pub fn composite_bitmap_rects(rects: &[DecodedBitmap]) -> Option<DecodedBitmap> {
    let valid: Vec<&DecodedBitmap> = rects.iter().filter(|r| r.is_valid()).collect();
    if valid.is_empty() {
        return None;
    }
    let min_x = valid.iter().map(|r| r.x as i64).min()?;
    let min_y = valid.iter().map(|r| r.y as i64).min()?;
    let max_x = valid
        .iter()
        .map(|r| r.x as i64 + r.w as i64)
        .max()?;
    let max_y = valid
        .iter()
        .map(|r| r.y as i64 + r.h as i64)
        .max()?;
    let cw = (max_x - min_x) as u64;
    let ch = (max_y - min_y) as u64;
    let total = cw.checked_mul(ch)?.checked_mul(4)?;
    if total > MAX_BITMAP_BYTES as u64 {
        return None;
    }
    let (cw, ch) = (cw as u32, ch as u32);
    let mut canvas = vec![0u8; total as usize];
    for r in valid {
        let dx = (r.x as i64 - min_x) as usize;
        let dy = (r.y as i64 - min_y) as usize;
        let row_bytes = r.w as usize * 4;
        for row in 0..r.h as usize {
            let src = row * row_bytes;
            let dst = ((dy + row) * cw as usize + dx) * 4;
            canvas[dst..dst + row_bytes].copy_from_slice(&r.bgra[src..src + row_bytes]);
        }
    }
    // The canvas origin fits `i32`: it is one input's corner verbatim.
    Some(DecodedBitmap {
        x: min_x as i32,
        y: min_y as i32,
        w: cw,
        h: ch,
        bgra: canvas,
    })
}

// ── SubtitleDecoder ──────────────────────────────────────────────────────────

/// Subtitle decoder: demuxer plus `AVCodecContext` for the first subtitle
/// stream, mirroring [`AudioDecoder`](crate::AudioDecoder)'s shape.
///
/// Call [`decode_one_event`](SubtitleDecoder::decode_one_event) in a loop
/// until it returns `Ok(None)` (EOF). Subtitle decoding is synchronous per
/// packet (`avcodec_decode_subtitle2`), so unlike audio/video there is no
/// NULL-packet flush drain: container EOF is decoder EOF.
pub struct SubtitleDecoder {
    demuxer: Demuxer,
    subtitle_stream_idx: i32,

    #[cfg(feature = "ffmpeg")]
    codec_ctx: *mut ffmpeg_sys_next::AVCodecContext,
    /// Timebase of the selected subtitle stream (`AVStream::time_base`).
    #[cfg(feature = "ffmpeg")]
    time_base: ffmpeg_sys_next::AVRational,
}

// SAFETY: all raw pointers are owned exclusively by this struct and not shared
// across threads. Moving `SubtitleDecoder` to a decode thread is safe.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for SubtitleDecoder {}

impl Drop for SubtitleDecoder {
    fn drop(&mut self) {
        #[cfg(feature = "ffmpeg")]
        // SAFETY: the context is owned by this struct; Drop runs exactly once.
        unsafe {
            if !self.codec_ctx.is_null() {
                ffmpeg_sys_next::avcodec_free_context(&mut self.codec_ctx);
            }
        }
    }
}

impl SubtitleDecoder {
    /// Open a media file and prepare the subtitle decoder for its first
    /// subtitle stream (the demuxer's classified track list decides what
    /// counts as subtitle).
    ///
    /// `interrupt` is a shared cancellation flag installed on the demuxer's
    /// `AVIOInterruptCB`; set it to abort a decode thread blocked in I/O.
    pub fn open(path: &str, interrupt: Arc<AtomicBool>) -> Result<Self, SubtitleError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (path, interrupt);
            return Err(DecodeError::NotBuilt.into());
        }

        #[cfg(feature = "ffmpeg")]
        {
            use ffmpeg_sys_next::*;

            // ── 1. Open the container ────────────────────────────────────
            let demuxer = Demuxer::open(path, crate::HwAccelKind::Software, interrupt)?;

            // ── 2. Select the first subtitle track ───────────────────────
            // The demuxer already classifies subtitle streams (mirroring
            // mpv `add_new_streams`, which skips data/attachment streams).
            let subtitle_index = demuxer
                .tracks()
                .iter()
                .find(|t| t.kind == crate::demux::TrackKind::Subtitle)
                .map(|t| t.index)
                .ok_or_else(|| SubtitleError::NoSubtitleStream {
                    path: path.to_owned(),
                })?;
            let codec_id = demuxer
                .streams()
                .iter()
                .find(|s| s.index == subtitle_index)
                .map(|s| s.codec_id)
                .ok_or_else(|| SubtitleError::NoSubtitleStream {
                    path: path.to_owned(),
                })?;
            let time_base = {
                let fmt_ctx = demuxer.as_ptr();
                // SAFETY: `subtitle_index` came from the probed track list,
                // so it is within `nb_streams` bounds.
                unsafe {
                    let st = *(*fmt_ctx).streams.add(subtitle_index as usize);
                    (*st).time_base
                }
            };
            let subtitle_stream_idx = subtitle_index as i32;

            // ── 3. Open the codec (software only: mpv HW-accelerates video) ─
            let codec =
                unsafe { avcodec_find_decoder(std::mem::transmute::<u32, AVCodecID>(codec_id)) };
            if codec.is_null() {
                return Err(SubtitleError::Init(format!(
                    "no subtitle decoder for codec_id={codec_id}"
                )));
            }

            let codec_ctx = unsafe { avcodec_alloc_context3(codec) };
            if codec_ctx.is_null() {
                return Err(SubtitleError::Init("avcodec_alloc_context3 failed (OOM)".into()));
            }

            let fmt_ctx = demuxer.as_ptr();
            // SAFETY: stream index re-validated above; `codecpar` is owned by
            // the open format context.
            let codecpar =
                unsafe { (*(*(*fmt_ctx).streams.add(subtitle_stream_idx as usize))).codecpar };
            let ret = unsafe { avcodec_parameters_to_context(codec_ctx, codecpar) };
            if ret < 0 {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(SubtitleError::Init(format!(
                    "avcodec_parameters_to_context failed (ret={ret})"
                )));
            }

            let ret = unsafe { avcodec_open2(codec_ctx, codec, std::ptr::null_mut()) };
            if ret < 0 {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(SubtitleError::Init(format!("avcodec_open2 failed (ret={ret})")));
            }

            tracing::info!(
                path,
                codec_id,
                stream = subtitle_stream_idx,
                "subtitle decoder opened"
            );

            Ok(SubtitleDecoder {
                demuxer,
                subtitle_stream_idx,
                codec_ctx,
                time_base,
            })
        }
    }

    /// Decode and return the next displayable subtitle event.
    ///
    /// Undecodable packets (`got_sub == 0`, errors), timeless packets, empty
    /// text, and end-of-display signals are skipped internally; the next
    /// packet is read instead. Returns `Ok(None)` at container EOF.
    pub fn decode_one_event(&mut self) -> Result<Option<DecodedSubtitle>, SubtitleError> {
        #[cfg(not(feature = "ffmpeg"))]
        return Err(DecodeError::NotBuilt.into());

        #[cfg(feature = "ffmpeg")]
        loop {
            match self.demuxer.read_packet()? {
                None => return Ok(None),
                Some(pkt) => {
                    if pkt.stream_index as i32 != self.subtitle_stream_idx {
                        continue; // skip audio/video packets
                    }
                    if let Some(ev) = self.decode_packet(&pkt)? {
                        return Ok(Some(ev));
                    }
                    // Skipped packet (see docstring): read the next one.
                }
            }
        }
    }

    /// FFmpeg stream index of the selected subtitle stream.
    pub fn subtitle_stream_index(&self) -> i32 {
        self.subtitle_stream_idx
    }

    /// Reference to the stream list from the underlying demuxer.
    pub fn streams(&self) -> &[crate::demux::StreamInfo] {
        self.demuxer.streams()
    }

    /// Seek to `target_us` microseconds from the start of the file.
    ///
    /// Snaps to the nearest preceding keyframe and flushes the codec so the
    /// next [`decode_one_event`](SubtitleDecoder::decode_one_event) calls
    /// decode from the seek target. Pair with the render-side
    /// `renderer.seek(target_us)` per the FEED SPEC.
    pub fn seek(&mut self, target_us: i64) -> Result<(), SubtitleError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = target_us;
            return Err(DecodeError::NotBuilt.into());
        }

        #[cfg(feature = "ffmpeg")]
        {
            self.demuxer.seek(target_us)?;
            // SAFETY: codec_ctx is owned by this struct and is valid for its
            // lifetime; flush_buffers only resets internal decoder state.
            unsafe { ffmpeg_sys_next::avcodec_flush_buffers(self.codec_ctx) };
            Ok(())
        }
    }

    /// Run one packet through `avcodec_decode_subtitle2` and convert a
    /// successful decode into an event. Returns `Ok(None)` for every
    /// skippable outcome (see [`SubtitleDecoder::decode_one_event`]).
    #[cfg(feature = "ffmpeg")]
    fn decode_packet(&self, pkt: &EncodedPacket) -> Result<Option<DecodedSubtitle>, SubtitleError> {
        use ffmpeg_sys_next::*;

        // Packet-side fallback timing (used when the decoder leaves `sub.pts`
        // unset). `duration_tb <= 0` means no usable end: pass `None` and let
        // the display-time rule decide.
        let packet_pts_us = if pkt.pts_tb != AV_NOPTS_VALUE {
            // SAFETY: pure timestamp rescale, no pointers involved.
            Some(unsafe { av_rescale_q(pkt.pts_tb, self.time_base, US_Q) })
        } else {
            None
        };
        let packet_end_us = match (packet_pts_us, pkt.duration_tb) {
            (Some(pts), d) if d > 0 => {
                // SAFETY: pure timestamp rescale, no pointers involved.
                Some(pts.saturating_add(unsafe { av_rescale_q(d, self.time_base, US_Q) }))
            }
            _ => None,
        };

        // SAFETY: `av_packet_ptr` is owned by `pkt` (allocated in
        // `Demuxer::read_packet`, freed in its `Drop`), alive for this call,
        // and only lent to the decoder read-only. `avsub` is zero-initialised
        // and freed below whenever the decoder produced output.
        unsafe {
            let mut avsub: AVSubtitle = std::mem::zeroed();
            let mut got_sub = 0;
            let res = avcodec_decode_subtitle2(
                self.codec_ctx,
                &mut avsub,
                &mut got_sub,
                pkt.av_packet_ptr as *const AVPacket,
            );
            if res < 0 || got_sub == 0 {
                return Ok(None);
            }
            let ev = avsubtitle_to_event(&avsub, packet_pts_us, packet_end_us);
            avsubtitle_free(&mut avsub);
            Ok(ev)
        }
    }
}

/// Convert a successful `avcodec_decode_subtitle2` output into an event.
///
/// Returns `None` for zero-rect end-of-display signals, timeless output,
/// empty text, and invalid bitmaps (all skippable per
/// [`SubtitleDecoder::decode_one_event`]).
///
/// # Safety
///
/// `avsub` must come from a successful decode (`got_sub != 0`) and must not
/// have been freed yet; `rects[0..num_rects]` are then valid per the
/// `avcodec_decode_subtitle2` contract. Only reads occur; the caller frees.
#[cfg(feature = "ffmpeg")]
unsafe fn avsubtitle_to_event(
    avsub: &ffmpeg_sys_next::AVSubtitle,
    packet_pts_us: Option<i64>,
    packet_end_us: Option<i64>,
) -> Option<DecodedSubtitle> {
    use ffmpeg_sys_next::AVSubtitleType;

    // SAFETY: guaranteed by the caller (see above). Every pointer below is
    // null-checked before dereference; hostile dimensions fail closed in the
    // pure helpers.
    unsafe {
        // Timing base: the decoder PTS wins (already µs), else the packet PTS.
        let base_us = if avsub.pts != ffmpeg_sys_next::AV_NOPTS_VALUE {
            Some(avsub.pts)
        } else {
            packet_pts_us
        };
        if avsub.num_rects == 0 {
            // End-of-display signal: our events self-terminate via `end_us`,
            // so there is nothing to emit.
            return None;
        }
        let mut ass_lines: Vec<String> = Vec::new();
        let mut plain_lines: Vec<String> = Vec::new();
        let mut bitmaps: Vec<DecodedBitmap> = Vec::new();
        for i in 0..avsub.num_rects as usize {
            let rect_ptr = *avsub.rects.add(i);
            if rect_ptr.is_null() {
                continue;
            }
            let r = &*rect_ptr;
            // NOTE: `type_` is bindgen's spelling of the C `type` field.
            match r.type_ {
                AVSubtitleType::SUBTITLE_TEXT => {
                    if !r.text.is_null() {
                        let s = CStr::from_ptr(r.text).to_string_lossy().into_owned();
                        if !s.is_empty() {
                            plain_lines.push(s);
                        }
                    }
                }
                AVSubtitleType::SUBTITLE_ASS => {
                    if !r.ass.is_null() {
                        let s = CStr::from_ptr(r.ass).to_string_lossy().into_owned();
                        if !s.is_empty() {
                            ass_lines.push(s);
                        }
                    }
                }
                AVSubtitleType::SUBTITLE_BITMAP => {
                    if let Some(b) = copy_bitmap_rect(r) {
                        bitmaps.push(b);
                    }
                }
                _ => continue, // SUBTITLE_NONE and any future kind: skip
            }
        }
        if !bitmaps.is_empty() {
            // Bitmap is authoritative when present (text fields of bitmap
            // decoders are approximations at best).
            let canvas = composite_bitmap_rects(&bitmaps)?;
            let (start, end) = resolve_event_timing(
                base_us,
                avsub.start_display_time,
                avsub.end_display_time,
                packet_end_us,
            )?;
            let ev = DecodedSubtitle {
                start_us: start,
                end_us: end,
                payload: DecodedSubtitlePayload::Bitmap(canvas),
            };
            return ev.is_valid().then_some(ev);
        }
        let text = pick_text_payload(&ass_lines, &plain_lines)?;
        let (start, end) = resolve_event_timing(
            base_us,
            avsub.start_display_time,
            avsub.end_display_time,
            packet_end_us,
        )?;
        let ev = DecodedSubtitle {
            start_us: start,
            end_us: end,
            payload: DecodedSubtitlePayload::Text(text),
        };
        ev.is_valid().then_some(ev)
    }
}

/// Copy one `SUBTITLE_BITMAP` rect out of FFmpeg memory into an owned
/// [`DecodedBitmap`]. Returns `None` for hostile dimensions, null planes, or
/// undersized buffers (fail closed, never trap).
///
/// # Safety
///
/// `r` must point to a live `AVSubtitleRect` from a successful decode (the
/// caller upholds this). Only reads occur.
#[cfg(feature = "ffmpeg")]
unsafe fn copy_bitmap_rect(r: &ffmpeg_sys_next::AVSubtitleRect) -> Option<DecodedBitmap> {
    // SAFETY: guaranteed by the caller; every length below is validated
    // before any byte is read.
    unsafe {
        if r.w <= 0 || r.h <= 0 {
            return None;
        }
        let (w, h) = (r.w as u32, r.h as u32);
        if r.nb_colors <= 0 || r.nb_colors > 256 {
            return None;
        }
        let nb = r.nb_colors as usize;
        let idx_ptr = r.data[0];
        let pal_ptr = r.data[1];
        if idx_ptr.is_null() || pal_ptr.is_null() {
            return None;
        }
        let stride = r.linesize[0];
        if stride < 0 || (stride as usize) < w as usize {
            return None;
        }
        let stride = stride as usize;
        let idx_len = (h as usize - 1)
            .checked_mul(stride)?
            .checked_add(w as usize)?;
        let indices = std::slice::from_raw_parts(idx_ptr as *const u8, idx_len);
        let palette = std::slice::from_raw_parts(pal_ptr as *const u8, nb * 4);
        let bgra = expand_paletted_rect(w, h, indices, stride, palette, nb)?;
        Some(DecodedBitmap {
            x: r.x,
            y: r.y,
            w,
            h,
            bgra,
        })
    }
}
