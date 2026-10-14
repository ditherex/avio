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

mod pool;
pub use pool::*;
mod core;
pub use core::VideoDecoder;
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

