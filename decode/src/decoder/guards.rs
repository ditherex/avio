//! Guard state shared between the `get_format` negotiation arms and the
//! decode loop: `GetFormatCtx` (callback context) and `AvFrameGuard`
//! (surface keep-alive). Split out of `decoder/mod.rs` verbatim.

#[cfg(feature = "ffmpeg")]
use std::sync::atomic::AtomicBool;

// ── GetFormatCtx ─────────────────────────────────────────────────────────────

/// Context passed through `AVCodecContext::opaque` to the `get_format`
/// callback so it can access the hw device context and set up `hw_frames_ctx`.
///
/// This struct is `Box`-allocated (pinned) before `avcodec_open2` is called.
/// Its address is stored in `avctx->opaque` and must remain stable for the
/// codec's lifetime.
#[cfg(feature = "ffmpeg")]
pub(crate) struct GetFormatCtx {
    /// Non-owning pointer into the `HwDeviceCtx`'s `AVBufferRef *`.
    /// Valid for the entire lifetime of `VideoDecoder` (which owns `HwDeviceCtx`).
    pub(crate) hw_device_ctx: *mut ffmpeg_sys_next::AVBufferRef,
    /// Set by the `get_format` callback when HW was requested but could not
    /// be set up (mpv `hwdec_failed`, `vd_lavc.c:1075-1086`): the HW pixfmt
    /// was not offered, or frames-context setup failed. Read via
    /// [`VideoDecoder::hwdec_failed`]. Reset at each `get_format` entry, so
    /// it reflects the latest negotiation — never a stale failure.
    pub(crate) hwdec_failed: AtomicBool,
}

// SAFETY: The pointer is only ever read (not written) from the callback, which
// runs on the decode thread. `VideoDecoder` owns both `GetFormatCtx` and
// `HwDeviceCtx`, ensuring the pointer remains valid.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for GetFormatCtx {}

// ── AvFrameGuard ─────────────────────────────────────────────────────────────

/// Keeps a decoded `AVFrame` clone alive until the `HwFrame` is dropped.
///
/// The clone holds a reference on the underlying `AVBufferRef`s (including the
/// VAAPI surface, if any), so the decoder's surface-pool slot stays busy while
/// the interop + render pipeline processes the frame. Dropping the guard unrefs
/// and frees the clone, returning the surface to the pool.
#[cfg(feature = "ffmpeg")]
pub(crate) struct AvFrameGuard {
    pub(crate) frame: *mut ffmpeg_sys_next::AVFrame,
}

#[cfg(feature = "ffmpeg")]
impl Drop for AvFrameGuard {
    fn drop(&mut self) {
        // SAFETY: `frame` is a heap-allocated AVFrame created by `av_frame_clone`
        // in `extract_frame` and owned exclusively by this guard.
        unsafe {
            ffmpeg_sys_next::av_frame_unref(self.frame);
            ffmpeg_sys_next::av_frame_free(&mut self.frame);
        }
    }
}

// SAFETY: the pointer is owned exclusively by this guard; drop is the only
// mutation, and it runs at most once when the Arc refcount reaches zero.
#[cfg(feature = "ffmpeg")]
unsafe impl Send for AvFrameGuard {}
#[cfg(feature = "ffmpeg")]
unsafe impl Sync for AvFrameGuard {}

