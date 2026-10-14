use std::os::raw::{c_int, c_void};

use crossbeam_channel::Sender;

use crate::playback::OutputFrame;
// ── Opaque frame handle ──────────────────────────────────────────────────────

/// Opaque handle to a presentable GPU texture returned by `engine_acquire_frame`.
///
/// The frame owns a reference on the render pipeline's output texture. When it
/// is dropped — via `engine_release_frame`, or at session shutdown — the frame
/// is returned over the recycle channel so the render thread can free the GPU
/// resources on the thread that owns them.
pub struct EngineFrame {
    /// Raw native texture handle (VkImage / ID3D12Resource* / MTLTexture*).
    pub(crate) native_handle: *mut c_void,
    /// Width / height of the frame.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// PTS in seconds.
    pub(crate) pts_seconds: f64,
    /// D3D11VA array slice (`AVFrame.data[1]`), 0 unless the frame carries a
    /// D3D11 payload. Read by `engine_d3d11_present_frame` (input-view
    /// slice) and exposed via `engine_frame_subresource`.
    pub(crate) subresource: u32,
    /// `DXGI_FORMAT` read from `GetDesc` at import, 0 unless D3D11.
    pub(crate) dxgi_format: u32,
    /// Source colour metadata (`AVCOL_*` values from the bitstream, cloned
    /// from the decoded frame). Read via the `engine_frame_color_*` getters.
    /// `AVCOL_*_UNSPECIFIED` (2) when the bitstream named no value.
    pub(crate) color_primaries: c_int,
    pub(crate) color_trc: c_int,
    pub(crate) colorspace: c_int,
    pub(crate) color_range: c_int,
    /// Visible crop insets (`AVFrame.crop_*`), cloned from the decoded frame
    /// through the render queue. Read via the `engine_frame_crop_*` getters.
    /// All zero means the full frame is visible.
    pub(crate) crop_left: u32,
    pub(crate) crop_top: u32,
    pub(crate) crop_right: u32,
    pub(crate) crop_bottom: u32,
    /// Clockwise display rotation in degrees (`0..360`, from displaymatrix
    /// side data). Read via `engine_frame_rotation_degrees`.
    pub(crate) rotation_degrees: c_int,
    /// Vertical display flip (negative displaymatrix determinant, 0/1).
    /// Read via `engine_frame_flip_vertical`.
    pub(crate) flip_vertical: c_int,
    /// Sample aspect ratio as a reduced pair (`AVFrame.sample_aspect_ratio`
    /// via the render queue; `0/0` = unspecified, present at container dims).
    ///
    /// Opaque-to-C today: no `engine_frame_sar_*` getters exist (new externs
    /// are an ABI-coordinator decision, so a getter follow-up adds only the
    /// externs, never a struct reshape — `check-header` stays green either
    /// way). The D3D11 present tail reads SAR off the queued `OutputFrame`,
    /// not these fields.
    ///
    /// `allow(dead_code)`: written at acquire, read by no extern yet — same
    /// convention as the `d3d12_device` slot. Remove when the getters land.
    #[allow(dead_code)]
    pub(crate) sar_num: c_int,
    /// Vertical SAR component (see [`EngineFrame::sar_num`]).
    #[allow(dead_code)]
    pub(crate) sar_den: c_int,
    /// Recycle plumbing: sends the backing frame back to the render thread.
    pub(crate) recycle: RecycleHandle,
}

/// Transport used by [`EngineFrame::drop`] to return a frame to the render
/// thread (mirrors `engine_release_frame`).
pub(crate) struct RecycleHandle {
    pub(crate) tx: Sender<OutputFrame>,
    pub(crate) frame: Option<OutputFrame>,
}

impl Drop for EngineFrame {
    fn drop(&mut self) {
        if let Some(frame) = self.recycle.frame.take() {
            // Best-effort: if the session is already shut down the channel is
            // disconnected and the frame is freed here (caller violated the
            // release-before-destroy contract).
            let _ = self.recycle.tx.send(frame);
        }
    }
}
