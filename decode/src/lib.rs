//! `engine-decode` — thin FFmpeg wrapper: demux, decode, hw_surface extraction.
//!
//! This crate intentionally does **not** expose the full `libavfilter` graph.
//! It does exactly three things:
//!
//! 1. Open a media container and probe stream info ([`demux::Demuxer`]).
//! 2. Decode packets into frames on hardware (VA-API, VideoToolbox, D3D11VA,
//!    NVDEC) via [`decoder::VideoDecoder`].
//! 3. Extract native hardware surface handles from `AVFrame` so the interop
//!    layer in `engine-interop` can import them into the GPU backend without a
//!    CPU round-trip.
//!
//! # Feature flags
//!
//! | Flag      | Effect |
//! |-----------|--------|
//! | `ffmpeg`  | Link against `ffmpeg-sys-next`. Without this flag the crate compiles but all decode operations return [`DecodeError::NotBuilt`]. |
//!
//! # Quick start (Phase 0)
//!
//! ```no_run
//! use engine_decode::{VideoDecoder, HwAccelKind};
//! use std::sync::atomic::AtomicBool;
//! use std::sync::Arc;
//!
//! let interrupt = Arc::new(AtomicBool::new(false));
//! let mut dec = VideoDecoder::open("video.mp4", HwAccelKind::Vaapi, None, interrupt).unwrap();
//! while let Some(frame) = dec.decode_one_frame().unwrap() {
//!     println!("frame #{} pts={:.3}s {}×{}",
//!         frame.frame_number, frame.pts_seconds(),
//!         frame.width, frame.height);
//! }
//! ```

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod audio;
pub mod decoder;
pub mod demux;
pub mod hw_accel;
pub mod hw_frame;
pub mod packet_queue;
pub mod subtitle;

pub use audio::{AudioDecoder, AudioFrame};
pub use decoder::VideoDecoder;
pub use hw_frame::{
    fit_content_rect, ColorMetadata, CpuFrame, CropRect, FrameOrientation, HwFrame, HwSurfaceHandle,
    SampleAspectRatio,
};

use engine_core::EngineError;
use thiserror::Error;

// ── DecodeError ──────────────────────────────────────────────────────────────

/// Decode-specific errors (augments [`EngineError`]).
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DecodeError {
    /// The `ffmpeg` feature flag was not enabled at compile time.
    #[error("engine-decode was compiled without the 'ffmpeg' feature")]
    NotBuilt,

    /// `avformat_open_input` or `avformat_find_stream_info` failed.
    #[error("failed to open or probe '{path}': FFmpeg error code {code}")]
    OpenFailed { path: String, code: i32 },

    /// No decodable video stream was found in the container.
    #[error("no video stream in '{path}'")]
    NoVideoStream { path: String },

    /// No decodable audio stream was found in the container.
    #[error("no audio stream in '{path}'")]
    NoAudioStream { path: String },

    /// Hardware accelerator context creation failed.
    #[error("hw accel init failed for {accel:?}: {msg}")]
    HwAccelInit { accel: HwAccelKind, msg: String },

    /// `avcodec_receive_frame` returned an unexpected error.
    #[error("receive_frame error (FFmpeg code {0})")]
    ReceiveFrame(i32),

    /// The native surface handle could not be extracted from `AVFrame`.
    #[error("hw surface extraction failed: {0}")]
    SurfaceExtract(String),

    /// Blocking I/O was aborted by the caller (shutdown). Not a hard error —
    /// the session should exit cleanly, exactly like mpv treating
    /// `AVERROR_EXIT` from the interrupt callback as a stop signal.
    #[error("decode interrupted")]
    Interrupted,
}

impl From<DecodeError> for EngineError {
    fn from(e: DecodeError) -> Self {
        EngineError::DecodeError {
            code: -1,
            msg: e.to_string(),
        }
    }
}

// ── HwAccelKind ─────────────────────────────────────────────────────────────

/// The hardware acceleration path to use for decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HwAccelKind {
    /// VA-API (Linux / AMD / Intel / Nouveau)
    Vaapi,
    /// NVDEC (Linux + Windows, Nvidia)
    Nvdec,
    /// VideoToolbox (macOS)
    VideoToolbox,
    /// D3D11VA (Windows)
    D3d11va,
    /// MediaCodec (Android; decode-shape only — device creation fails closed
    /// until the NDK wave wires the app `ANativeWindow` surface, docs/31 M2).
    MediaCodec,
    /// VDPAU (Linux/X11; readback-first — decode + `av_hwframe_transfer_data`
    /// download into the shared `render_software_upload` tail. No zero-copy
    /// mapper: mpv's only VDPAU mapper is GL/X11-gated (`vdpau-gl`) and the
    /// verdict keeps it OUT, docs/04-decisions.md 2026-10-13 VDPAU entry).
    Vdpau,
    /// Software fallback (CPU decode, no zero-copy).
    Software,
}

impl std::fmt::Display for HwAccelKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Vaapi => "vaapi",
            Self::Nvdec => "nvdec",
            Self::VideoToolbox => "videotoolbox",
            Self::D3d11va => "d3d11va",
            Self::MediaCodec => "mediacodec",
            Self::Vdpau => "vdpau",
            Self::Software => "software",
        };
        f.write_str(s)
    }
}
