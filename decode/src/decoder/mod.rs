//! Video decoder: ties the demuxer, HW device context, and AVCodecContext
//! together into a single "give me the next frame" interface.
//!
//! # Phase 0 scope
//!
//! * Opens a file via [`Demuxer`].
//! * Creates a VAAPI (or software) hardware device context via [`HwDeviceCtx`].
//! * Opens the video codec with `avcodec_open2`, setting `hw_device_ctx`.
//! * Runs the send-packet / receive-frame loop.
//! * Returns [`HwFrame`]s with `VASurfaceID` handles (or software pixel data).
//!
//! The `get_format` callback (see [`get_format_vaapi`]) selects
//! `AV_PIX_FMT_VAAPI` when the decoder offers it, and sets up
//! `hw_frames_ctx` via `avcodec_get_hw_frames_parameters` exactly the way
//! mpv's `vd_lavc.c:init_generic_hwaccel` does.
//!
//! # References (mpv source)
//!
//! * `video/decode/vd_lavc.c` — `init_avctx`, `init_generic_hwaccel`,
//!   `get_format_hwdec`, `filter_output_func`
//! * `video/vaapi.c` — `va_initialize`, `va_get_colorspace_flag`

#[cfg(feature = "ffmpeg")]
use crate::hw_frame::color_metadata_from_av_frame;
#[cfg(feature = "ffmpeg")]
use crate::hw_frame::{crop_from_av_frame, orientation_from_av_frame, sar_from_av_frame};
use crate::{
    demux::Demuxer,
    hw_accel::HwDeviceCtx,
    hw_frame::{HwFrame, HwSurfaceHandle},
    DecodeError, HwAccelKind,
};
use engine_core::protocols::ByteSource;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

mod pool;
pub use pool::*;
mod tiers;
pub use tiers::{MediacodecProbeTier, VdpauProbeTier};
mod frames;
// `vdpau_*` are consumed only by the tiers test modules under `cfg(test)`;
#[cfg(feature = "ffmpeg")]
#[allow(unused_imports)]
pub(crate) use frames::{
    nvdec_handle_from_frame, nvdec_layout_from_frame, vdpau_handle_from_frame,
    vdpau_transfer_to_cpu,
};
mod guards;
#[cfg(feature = "ffmpeg")]
pub(crate) use guards::{AvFrameGuard, GetFormatCtx};
mod negotiate;
// Some names below are consumed only by the probe/negotiation test modules
// under `cfg(test)`; the scoped allow keeps the non-test build quiet.
#[cfg(feature = "ffmpeg")]
#[allow(unused_imports)]
pub(crate) use negotiate::{
    get_format_callback_for, get_format_cuda, get_format_mediacodec, get_format_vaapi,
    get_format_vdpau, hwaccel_format_flagged, offer_contains,
};

// ── AVERROR helpers ──────────────────────────────────────────────────────────

/// `AVERROR(EAGAIN)` — the decoder needs more input before it can produce
/// a frame. Not an error; the caller should send another packet.
// errno EAGAIN differs per OS (Linux/Windows: 11; macOS: 35) — a single
// hardcoded value miscompares on the other platforms.
#[cfg(target_os = "macos")]
const AVERROR_EAGAIN: i32 = -35;
#[cfg(not(target_os = "macos"))]
const AVERROR_EAGAIN: i32 = -11;

// ── VideoDecoder ─────────────────────────────────────────────────────────────

/// Video decoder: demuxer + hw device context + AVCodecContext.
///
/// Call [`decode_one_frame`][VideoDecoder::decode_one_frame] in a loop until
/// it returns `Ok(None)` (EOF).
pub struct VideoDecoder {
    demuxer: Demuxer,
    _hw_device: HwDeviceCtx,
    video_stream_idx: i32,
    frame_number: u64,
    flushing: bool, // true once EOF packet has been sent
    /// Packet the decoder refused with `EAGAIN` (input full), retried before
    /// any new read so no stream data is ever silently dropped.
    #[cfg(feature = "ffmpeg")]
    pending_packet: Option<crate::demux::EncodedPacket>,

    #[cfg(feature = "ffmpeg")]
    codec_ctx: *mut ffmpeg_sys_next::AVCodecContext,
    #[cfg(feature = "ffmpeg")]
    av_frame: *mut ffmpeg_sys_next::AVFrame,
    /// Timebase of the selected video stream (`AVStream::time_base`).
    #[cfg(feature = "ffmpeg")]
    time_base: ffmpeg_sys_next::AVRational,

    /// Pinned context for the get_format callback.
    #[cfg(feature = "ffmpeg")]
    _get_format_ctx: Box<GetFormatCtx>,
}

// SAFETY: all raw pointers are owned exclusively by this struct and not shared
// across threads. Moving `VideoDecoder` to a decode thread is safe.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for VideoDecoder {}

impl Drop for VideoDecoder {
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

impl VideoDecoder {
    /// Open a video file and prepare the decoder for `hw_kind`.
    ///
    /// `device_path` — DRM render node for VAAPI (e.g. `"/dev/dri/renderD128"`).
    /// Pass `None` to use the default (`/dev/dri/renderD128` on Linux).
    ///
    /// `interrupt` is a shared cancellation flag installed on the demuxer's
    /// `AVIOInterruptCB`; set it to abort a decode thread blocked in I/O.
    pub fn open(
        path: &str,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (path, hw_kind, device_path, interrupt);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            // ── 1. Open the container ────────────────────────────────────────
            let demuxer = Demuxer::open(path, hw_kind, interrupt)?;
            return Self::from_demuxer(demuxer, path, hw_kind, device_path);
        }
    }

    /// Open a video file like [`VideoDecoder::open`], but decode on a
    /// caller-supplied GPU device (Blocker B wiring).
    ///
    /// `native_device` is forwarded to [`HwDeviceCtx::create`] — see its
    /// safety contract. With `HwAccelKind::D3d11va` + `Some(device)` the
    /// decoder wraps the engine's shared `ID3D11Device`; with `None` this is
    /// exactly [`VideoDecoder::open`].
    pub fn open_with_native_device(
        path: &str,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        native_device: Option<*mut std::ffi::c_void>,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (path, hw_kind, device_path, native_device, interrupt);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            let demuxer = Demuxer::open(path, hw_kind, interrupt)?;
            return Self::from_demuxer_with_native_device(
                demuxer,
                path,
                hw_kind,
                device_path,
                native_device,
            );
        }
    }

    /// Open a custom-protocol stream through a registered handler source
    /// (S12b demux entry point — see [`Demuxer::open_custom`]).
    ///
    /// `display_name` (usually the full URL) is metadata only; credentials
    /// must already be redacted (see `ffi::redact_url`).
    pub fn open_custom(
        display_name: &str,
        source: Box<dyn ByteSource>,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (display_name, source, hw_kind, device_path, interrupt);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            // ── 1. Open the container through the custom-IO bridge ──────────
            let demuxer = Demuxer::open_custom(display_name, source, interrupt)?;
            return Self::from_demuxer(demuxer, display_name, hw_kind, device_path);
        }
    }

    /// Open a custom-protocol stream like [`VideoDecoder::open_custom`], but
    /// decode on a caller-supplied GPU device (see
    /// [`VideoDecoder::open_with_native_device`]).
    pub fn open_custom_with_native_device(
        display_name: &str,
        source: Box<dyn ByteSource>,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        native_device: Option<*mut std::ffi::c_void>,
        interrupt: Arc<AtomicBool>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (
                display_name,
                source,
                hw_kind,
                device_path,
                native_device,
                interrupt,
            );
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            let demuxer = Demuxer::open_custom(display_name, source, interrupt)?;
            return Self::from_demuxer_with_native_device(
                demuxer,
                display_name,
                hw_kind,
                device_path,
                native_device,
            );
        }
    }

    /// Steps 2–4 of [`VideoDecoder::open`], shared with [`VideoDecoder::open_custom`]:
    /// codec setup for the first video stream of an already-opened demuxer.
    ///
    /// Uses FFmpeg's own device for HW kinds (no shared device to wrap).
    #[cfg(feature = "ffmpeg")]
    fn from_demuxer(
        demuxer: Demuxer,
        path: &str,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
    ) -> Result<Self, DecodeError> {
        Self::from_demuxer_with_native_device(demuxer, path, hw_kind, device_path, None)
    }

    /// [`VideoDecoder::from_demuxer`] with a caller-supplied GPU device.
    ///
    /// `native_device` — e.g. a borrowed `ID3D11Device *` the caller has
    /// `AddRef`'d for FFmpeg (see [`HwDeviceCtx::create`]). `Some` with
    /// `HwAccelKind::D3d11va` takes the wrap path (Blocker B) so decode runs
    /// on the engine's shared device; `None` (or any other kind) lets FFmpeg
    /// create its own device as before.
    #[cfg(feature = "ffmpeg")]
    fn from_demuxer_with_native_device(
        demuxer: Demuxer,
        path: &str,
        hw_kind: HwAccelKind,
        device_path: Option<&str>,
        native_device: Option<*mut std::ffi::c_void>,
    ) -> Result<Self, DecodeError> {
        {
            use ffmpeg_sys_next::*;

            // Find the first video stream.
            let (video_stream_idx, codec_id, time_base) = demuxer
                .streams()
                .iter()
                .find(|s| s.is_video)
                .map(|s| {
                    // Re-read stream to get time_base directly.
                    let fmt_ctx = demuxer.as_ptr();
                    let st = unsafe { *(*fmt_ctx).streams.add(s.index as usize) };
                    let tb = unsafe { (*st).time_base };
                    (s.index as i32, s.codec_id, tb)
                })
                .ok_or_else(|| DecodeError::NoVideoStream {
                    path: path.to_owned(),
                })?;

            // ── 2. Create the hardware device context ─────────────────────────
            // `native_device` selects the D3D11VA wrap path (Blocker B);
            // otherwise FFmpeg creates its own device as before.
            let hw_device = HwDeviceCtx::create(hw_kind, device_path, native_device)?;

            // ── 3. Open the codec ─────────────────────────────────────────────
            let codec =
                unsafe { avcodec_find_decoder(std::mem::transmute::<u32, AVCodecID>(codec_id)) };
            if codec.is_null() {
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: format!("no decoder for codec_id={codec_id}"),
                });
            }

            let codec_ctx = unsafe { avcodec_alloc_context3(codec) };
            if codec_ctx.is_null() {
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: "avcodec_alloc_context3 failed (OOM)".into(),
                });
            }

            // Copy codec parameters from the stream.
            let fmt_ctx = demuxer.as_ptr();
            let codecpar =
                unsafe { (*(*(*fmt_ctx).streams.add(video_stream_idx as usize))).codecpar };
            let ret = unsafe { avcodec_parameters_to_context(codec_ctx, codecpar) };
            if ret < 0 {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: format!("avcodec_parameters_to_context failed (ret={ret})"),
                });
            }

            // Attach the hw device context — FFmpeg will allocate hw_frames_ctx
            // automatically if the decoder supports it, or the get_format
            // callback will do it explicitly.
            unsafe {
                (*codec_ctx).hw_device_ctx = hw_device.av_ref();
            }

            // Pin the GetFormatCtx on the heap so its address is stable.
            let get_format_ctx = Box::new(GetFormatCtx {
                hw_device_ctx: hw_device.as_ptr(),
                hwdec_failed: AtomicBool::new(false),
            });

            // Store a raw pointer to it in avctx->opaque for the callback.
            // Negotiation arm per HW kind (mpv `get_format_hwdec` shape):
            // D3D11VA/CUDA/VideoToolbox select their HW pixfmt or record
            // `hwdec_failed` and fall back LOUD; VAAPI/Software keep the
            // legacy arm, which falls back to the software default when
            // VAAPI is not offered.
            unsafe {
                (*codec_ctx).opaque =
                    &*get_format_ctx as *const GetFormatCtx as *mut std::ffi::c_void;
                (*codec_ctx).get_format = Some(get_format_callback_for(hw_kind));
            }

            // Use multiple threads for software decode; hw decode handles
            // threading internally.
            if hw_kind == HwAccelKind::Software {
                unsafe {
                    (*codec_ctx).thread_count = 0; // FFmpeg picks optimal count
                }
            }

            let ret = unsafe { avcodec_open2(codec_ctx, codec, std::ptr::null_mut()) };
            if ret < 0 {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: format!("avcodec_open2 failed (ret={ret})"),
                });
            }

            // ── 4. Allocate a reusable AVFrame ────────────────────────────────
            let av_frame = unsafe { av_frame_alloc() };
            if av_frame.is_null() {
                unsafe { avcodec_free_context(&mut (codec_ctx as *mut _)) };
                return Err(DecodeError::HwAccelInit {
                    accel: hw_kind,
                    msg: "av_frame_alloc failed (OOM)".into(),
                });
            }

            tracing::info!(
                path,
                codec_id,
                hw     = %hw_kind,
                stream = video_stream_idx,
                "decoder opened"
            );

            Ok(VideoDecoder {
                demuxer,
                _hw_device: hw_device,
                video_stream_idx,
                frame_number: 0,
                flushing: false,
                #[cfg(feature = "ffmpeg")]
                pending_packet: None,
                codec_ctx,
                av_frame,
                time_base,
                _get_format_ctx: get_format_ctx,
            })
        }
    }

    /// Decode and return the next available video frame.
    ///
    /// Returns `Ok(None)` when the stream is fully drained (EOF + decoder
    /// flushed). Returns `Err` on a hard decode error.
    ///
    /// The `HwFrame::handle` will be:
    /// * `HwSurfaceHandle::Vaapi` when hw_kind is `Vaapi` and the codec
    ///   offered `AV_PIX_FMT_VAAPI`.
    /// * `HwSurfaceHandle::Software` for software-decoded frames.
    pub fn decode_one_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        return Err(DecodeError::NotBuilt);

        #[cfg(feature = "ffmpeg")]
        {
            use ffmpeg_sys_next::*;

            loop {
                // ── Try to pull a frame from the decoder first ─────────────
                let ret = unsafe { avcodec_receive_frame(self.codec_ctx, self.av_frame) };

                if ret == 0 {
                    // Got a decoded frame.
                    let frame = self.extract_frame()?;
                    return Ok(Some(frame));
                }

                if ret == AVERROR_EOF {
                    // Decoder fully drained.
                    return Ok(None);
                }

                if ret != AVERROR_EAGAIN {
                    return Err(DecodeError::ReceiveFrame(ret));
                }

                // AVERROR(EAGAIN) — decoder needs more input.

                if self.flushing {
                    // We already sent the EOF packet; keep draining until the
                    // decoder says AVERROR_EOF.
                    continue;
                }

                // A packet refused with EAGAIN is retried before any new
                // read: dropping it would lose stream data the decoder may
                // only report as corruption much later.
                let pkt = match self.pending_packet.take() {
                    Some(pkt) => Some(pkt),
                    None => self.demuxer.read_packet()?,
                };
                // ── Read the next packet from the demuxer ──────────────────
                match pkt {
                    None => {
                        // Container EOF — flush the decoder.
                        let ret = unsafe { avcodec_send_packet(self.codec_ctx, std::ptr::null()) };
                        if ret < 0 && ret != AVERROR_EAGAIN {
                            return Err(DecodeError::ReceiveFrame(ret));
                        }
                        self.flushing = true;
                    }
                    Some(pkt) => {
                        // Skip packets that belong to other streams (audio, subtitles…).
                        if pkt.stream_index as i32 != self.video_stream_idx {
                            continue;
                        }

                        let av_pkt = pkt.av_packet_ptr as *const AVPacket;
                        let ret = unsafe { avcodec_send_packet(self.codec_ctx, av_pkt) };
                        // AVERROR(EAGAIN) here means the internal queue is full;
                        // stash the packet and retry it after receiving a frame.
                        if ret == AVERROR_EAGAIN {
                            self.pending_packet = Some(pkt);
                            continue;
                        }
                        if ret < 0 {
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

    /// Whether the last `get_format` negotiation failed to set up hardware
    /// decode (mpv `hwdec_failed` semantics).
    ///
    /// `true` means HW was requested but the decoder fell back to software —
    /// the HW pixfmt was not offered or frames-context setup failed — and the
    /// frames coming out are *not* hardware surfaces. Without the `ffmpeg`
    /// feature this is always `false`.
    pub fn hwdec_failed(&self) -> bool {
        #[cfg(feature = "ffmpeg")]
        {
            self._get_format_ctx
                .hwdec_failed
                .load(std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(feature = "ffmpeg"))]
        {
            false
        }
    }

    /// Seek to `target_us` microseconds from the start of the file.
    ///
    /// Snaps to the nearest preceding keyframe (via the demuxer), flushes the
    /// codec so the next [`decode_one_frame`](VideoDecoder::decode_one_frame)
    /// calls decode from the seek target, and resets the flushing state.
    pub fn seek(&mut self, target_us: i64) -> Result<(), DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        return Err(DecodeError::NotBuilt);

        #[cfg(feature = "ffmpeg")]
        {
            self.demuxer.seek(target_us)?;
            // SAFETY: codec_ctx is owned by this struct and is valid for its
            // lifetime; flush_buffers only resets internal decoder state.
            unsafe { ffmpeg_sys_next::avcodec_flush_buffers(self.codec_ctx) };
            self.flushing = false;
            self.pending_packet = None;
            Ok(())
        }
    }

    // ── Private helpers ──────────────────────────────────────────────────────

    /// Extract an [`HwFrame`] from the current `av_frame` contents and unref it.
    #[cfg(feature = "ffmpeg")]
    fn extract_frame(&mut self) -> Result<HwFrame, DecodeError> {
        use ffmpeg_sys_next::*;

        // SAFETY: self.av_frame was successfully filled by avcodec_receive_frame.
        let frame = unsafe { &*self.av_frame };
        let fmt = frame.format;

        let handle = self.extract_surface_handle(frame, fmt)?;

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

        let duration_us = if frame.duration > 0 {
            unsafe {
                av_rescale_q(
                    frame.duration,
                    self.time_base,
                    AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                )
            }
        } else {
            0
        };

        let color = color_metadata_from_av_frame(frame);
        let crop = crop_from_av_frame(frame);
        let orientation = orientation_from_av_frame(frame);
        // SAR precedence mirrors mpv `f_decoder_wrapper.c:640-677`: the
        // decoded frame's SAR wins when the decoder reports one ("Using
        // bitstream aspect ratio"); when the decoder leaves it unset (0:0 —
        // "unknown bitstream aspect ratio", exactly what SW VP9 vends here)
        // the container SAR applies ("Using container aspect ratio"). A final
        // all-unset state stays `(0, 0)`, whose display-size math is the
        // container dims — observably identical to mpv's "Assume square
        // pixels" 1:1 fill-in.
        let mut sar = sar_from_av_frame(frame);
        if sar.is_unspecified() {
            sar = self
                .demuxer
                .streams()
                .iter()
                .find(|s| s.index as i32 == self.video_stream_idx)
                .map(|s| s.sar)
                .unwrap_or_default();
        }
        let width = frame.width as u32;
        let height = frame.height as u32;
        let frame_number = self.frame_number;

        // Keep the backing surface (or software buffer) alive for the interop
        // layer by attaching a refcounted AVFrame clone to the HwFrame; then
        // unref the reusable AVFrame so the next avcodec_receive_frame can fill
        // it again. (The HwFrame's drop guard returns the surface to the pool.)
        let clone = unsafe { av_frame_clone(self.av_frame) };
        if clone.is_null() {
            return Err(DecodeError::SurfaceExtract(
                "av_frame_clone failed (OOM)".into(),
            ));
        }
        unsafe { av_frame_unref(self.av_frame) };
        self.frame_number += 1;

        let mut hw = HwFrame::new(
            handle,
            pts_us,
            duration_us,
            width,
            height,
            frame_number,
            color,
        );
        hw.crop = crop;
        hw.orientation = orientation;
        hw.sar = sar;
        Ok(hw.with_drop_guard(Arc::new(AvFrameGuard { frame: clone })))
    }

    /// Extract the platform-specific surface handle from a decoded `AVFrame`.
    #[cfg(feature = "ffmpeg")]
    fn extract_surface_handle(
        &self,
        frame: &ffmpeg_sys_next::AVFrame,
        fmt: i32,
    ) -> Result<HwSurfaceHandle, DecodeError> {
        use ffmpeg_sys_next::AVPixelFormat;

        #[cfg(target_os = "linux")]
        if fmt == AVPixelFormat::AV_PIX_FMT_VAAPI as i32 {
            // The VAAPI surface ID is stored in data[3] as a uintptr_t.
            // See FFmpeg's `hwcontext_vaapi.c:vaapi_transfer_data_from`.
            // mpv reference: `video/mp_image.c:mp_image_hw_upload` and
            //               `video/decode/vd_lavc.c:receive_frame`.
            let surface_id = frame.data[3] as usize as u32;
            // The DRM fd is owned by `_hw_device` and valid for the decoder's
            // lifetime.  The interop layer uses it (read-only) for
            // `vaGetDisplayDRM` + `vaExportSurfaceHandle`.
            return Ok(HwSurfaceHandle::Vaapi {
                surface_id,
                drm_device_fd: self._hw_device.drm_fd(),
            });
        }

        // Linux NVDEC/CUDA: data[i] hold `CUdeviceptr` values exactly as
        // system-memory frames hold plane pointers (FFmpeg
        // `libavutil/pixfmt.h:257-258`). mpv reads the same fields as
        // planes and strides (`video/mp_image.c:1105-1108`
        // `mp_image_from_av_frame`, `video/out/hwdec/hwdec_cuda.c:250-251`
        // `mapper_map`).
        //
        // The handle holds the luma pointer only. The chroma pointer,
        // pitches, format, and CUDA context travel in `NvdecFrameLayout`
        // (see `HwFrame::nvdec_layout`). A null luma pointer fails closed
        // here. It never falls through to the software arm below (that
        // would misread device pointers as CPU planes).
        #[cfg(target_os = "linux")]
        if fmt == AVPixelFormat::AV_PIX_FMT_CUDA as i32 {
            return nvdec_handle_from_frame(frame);
        }

        // Windows D3D11VA: data[0] is the `ID3D11Texture2D *`, data[1] the
        // array index as `intptr_t` (Blocker A extraction arm).
        //
        // FFmpeg 7.1 `libavutil/pixfmt.h:326-336`: "data[0] contains a
        // ID3D11Texture2D pointer, and data[1] contains the texture array
        // index of the frame as intptr_t". Same contract mpv's native mapper
        // reads (`video/out/d3d11/hwdec_d3d11va.c:247-252`); the array texture
        // is required (`hwcontext_d3d11va.h:26-28`). Dims/format come from
        // `GetDesc` at import, never from the `AVFrame` w/h.
        //
        // A null texture or an out-of-range index fails closed
        // (`SurfaceExtract`) — never a silent skip, and never a fallthrough
        // to the software arm below (that would copy HW bytes as CPU planes).
        #[cfg(target_os = "windows")]
        if fmt == AVPixelFormat::AV_PIX_FMT_D3D11 as i32 {
            let texture_ptr = frame.data[0] as *mut std::ffi::c_void;
            if texture_ptr.is_null() {
                return Err(DecodeError::SurfaceExtract(
                    "D3D11 frame with null texture pointer (data[0])".into(),
                ));
            }
            let subresource = u32::try_from(frame.data[1] as usize).map_err(|_| {
                DecodeError::SurfaceExtract(
                    "D3D11 subresource index (data[1]) out of u32 range".into(),
                )
            })?;
            return Ok(HwSurfaceHandle::D3d11va {
                texture_ptr,
                subresource,
            });
        }

        // VideoToolbox: `data[3]` holds the `CVPixelBufferRef` (mpv
        // `video/out/hwdec/hwdec_vt_pl.m:220` reads `planes[3]` and retains
        // it). The `AvFrameGuard` clone on the `HwFrame` keeps the owning
        // `AVFrame` alive, so the buffer outlives the handle. A null buffer
        // fails closed. Off macOS there is no `VideoToolbox` handle variant
        // and no consumer, so the format fails closed here too — it must
        // never reach the software arm below (that would misread a
        // `CVPixelBufferRef` as CPU planes).
        if fmt == AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX as i32 {
            #[cfg(target_os = "macos")]
            {
                let pixbuf = frame.data[3] as *mut std::ffi::c_void;
                if pixbuf.is_null() {
                    return Err(DecodeError::SurfaceExtract(
                        "VideoToolbox frame with null pixel buffer (data[3])".into(),
                    ));
                }
                return Ok(HwSurfaceHandle::VideoToolbox {
                    cv_pixel_buffer: pixbuf,
                });
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Err(DecodeError::SurfaceExtract(
                    "VideoToolbox frame on a build without a CVPixelBuffer consumer".into(),
                ));
            }
        }

        // MediaCodec: `data[3]` holds the `AVMediaCodecBuffer *` (mpv
        // `video/out/hwdec/hwdec_aimagereader.c:343` reads `planes[3]` and
        // releases it with render set at `:346`). The `AvFrameGuard` clone on
        // the `HwFrame` keeps the owning `AVFrame` alive, so the buffer
        // outlives the handle. A null buffer fails closed. Off Android there
        // is no `MediaCodec` handle variant and no consumer (release +
        // `AImageReader` import land with the NDK wave, docs/31 M3–M4), so
        // the format fails closed here too — it must never reach the
        // software arm below (that would misread an opaque buffer pointer as
        // CPU planes) nor pass silent (that would fake device support).
        if fmt == AVPixelFormat::AV_PIX_FMT_MEDIACODEC as i32 {
            #[cfg(target_os = "android")]
            {
                let buffer = frame.data[3] as *mut std::ffi::c_void;
                if buffer.is_null() {
                    return Err(DecodeError::SurfaceExtract(
                        "MediaCodec frame with null output buffer (data[3])".into(),
                    ));
                }
                return Ok(HwSurfaceHandle::MediaCodec { buffer_ptr: buffer });
            }
            #[cfg(not(target_os = "android"))]
            {
                return Err(DecodeError::SurfaceExtract(
                    "MediaCodec frame on a build without an AImageReader consumer \
                     (Android NDK wave wires release + import per docs/31 M3-M4)"
                        .into(),
                ));
            }
        }

        // VDPAU: `data[3]` holds the `VdpVideoSurface` — the one HW payload
        // slot stated in FFmpeg header text (`libavutil/pixfmt.h:194`), which
        // reaches us verbatim (mpv copies `data[]` into planes verbatim,
        // `video/mp_image.c:1105-1108`). See [`vdpau_handle_from_frame`] for
        // the fail-closed gates (null slot, off-Linux builds): the surface
        // id must never reach the software arm below (that would misread a
        // surface id as CPU planes) nor pass silent (that would fake device
        // support).
        if fmt == AVPixelFormat::AV_PIX_FMT_VDPAU as i32 {
            return vdpau_handle_from_frame(frame);
        }

        // Fail closed for any other hardware format. FFmpeg marks every
        // hwaccel format with `AV_PIX_FMT_FLAG_HWACCEL`; a flagged format
        // that no arm above claimed means negotiation and extraction
        // disagree, and the software arm below would misread device memory
        // as CPU planes. This also pins CUDA/D3D11 formats on platforms
        // whose arms are compiled out.
        if hwaccel_format_flagged(fmt) {
            return Err(DecodeError::SurfaceExtract(format!(
                "hardware pixel format {fmt} has no extraction arm on this platform"
            )));
        }

        // Software / CPU frame — data[0] points to the luma plane.
        if fmt >= 0 {
            return Ok(HwSurfaceHandle::Software {
                width: frame.width as u32,
                height: frame.height as u32,
                pix_fmt: fmt,
            });
        }

        Err(DecodeError::SurfaceExtract(format!(
            "unknown pixel format {fmt} in decoded frame"
        )))
    }
}

// ── AVCodecID transmute helper ───────────────────────────────────────────────

// We store codec_id as u32 in StreamInfo; transmuting back to AVCodecID is
// safe because avcodec stores exactly those u32 values.
#[cfg(feature = "ffmpeg")]
impl VideoDecoder {
    fn time_base_for_stream(demuxer: &Demuxer, stream_idx: i32) -> ffmpeg_sys_next::AVRational {
        use ffmpeg_sys_next::AVRational;
        let fmt_ctx = demuxer.as_ptr();
        unsafe {
            let st = *(*fmt_ctx).streams.add(stream_idx as usize);
            (*st).time_base
        }
    }
}

// Re-export constructor helper
#[cfg(feature = "ffmpeg")]
impl VideoDecoder {
    // (time_base was inlined into open(); this stub silences dead_code)
    #[allow(dead_code)]
    fn _time_base(&self) -> ffmpeg_sys_next::AVRational {
        self.time_base
    }
}

