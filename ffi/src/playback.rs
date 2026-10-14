//! Playback session — the Phase 2 decode→render→output pipeline.
//!
//! # Thread model (2 threads per session)
//!
//! ```text
//!                bounded frame channel             bounded output queue
//!  decode thread ────────────────► render thread ────────────────► caller
//!     (FFmpeg)                    (interop + libplacebo)          (engine_acquire_frame)
//!        ▲                              │
//!        └──── ctrl channel ◄────────────┴──── recycle channel ────► EngineFrame drop
//!             (seek / shutdown)              (frame returned for    │
//!                                             render-thread drop)   └ engine_release_frame
//! ```
//!
//! * **Decode thread** — runs [`DecodeSource`] (FFmpeg demux/decode by
//!   default), pushes decoded [`HwFrame`]s into a bounded channel. Stays alive
//!   at EOF so a later seek can restart it.
//! * **Render thread** — pops frames, imports the native surface into Vulkan
//!   and runs the libplacebo pipeline, pushes [`OutputFrame`]s into the bounded
//!   output queue. Owns the libplacebo pipeline, so all `pl_*` teardown happens
//!   on this thread.
//! * Both loops gate on a `playing` flag so a paused session burns no GPU/CPU.
//!
//! # Design notes (see docs/04-decisions.md)
//!
//! * The output queue **evicts the oldest frame** when full (mpv semantics) so
//!   the caller always gets the freshest frame.
//! * Dropping an [`OutputFrame`] runs its `recycle_drop` closure — always on
//!   the render thread — returning GPU textures to their owning thread.
//! * A seek is issued over the ctrl channel; the decode thread seeks the
//!   decoder and then pushes a `SeekFlush` marker **on the same FIFO channel**
//!   (a blocking send, so it cannot be dropped when the channel is momentarily
//!   full) ahead of any post-seek frame. The render thread then drains the
//!   channel, clears the output queue of pre-seek frames, and fires exactly one
//!   `SeekComplete` on the first post-seek frame — mirroring mpv's
//!   `mp_seek` → `reset_playback_state` + `handle_playback_restart`.
//!
//! # Testability
//!
//! Both worker loops are parameterised: [`PlaybackSession::new`] takes a
//! [`DecodeSource`] (FFmpeg by default) and the render loop operates on
//! [`HwFrame`]s, so the unit tests drive the real queue/acquire/release logic
//! with synthetic software frames and no GPU.

use std::collections::VecDeque;
use std::os::raw::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, Sender};
use engine_audio::AudioPump;
use engine_core::{
    EngineError, EngineEvent, EventBus, MediaClock, PlaybackParams, PlaybackState, PropertyRegistry,
};
use engine_decode::{
    AudioDecoder, AudioFrame, ColorMetadata, CropRect, DecodeError, FrameOrientation, HwFrame,
    SampleAspectRatio, VideoDecoder,
};
use engine_gpu_d3d::{D3d12Device, D3dDevice, D3dFrame};
#[cfg(target_os = "macos")]
use engine_gpu_metal::MetalDevice;
use parking_lot::Mutex;

// ── Frames-in-flight bounds (Mode-A sync contract, docs/24 §2.4) ────────────
//
// Per-backend ordering rule, written down before hardware runs:
// * D3D11: one shared device orders decode writes and embedder reads. The
//   embedder may `Present` freely (thread-safe) but must not issue immediate-
//   context work concurrently with engine calls. No fences (docs/22 §1f).
// * Vulkan: semaphore plumbing (`wait`/`signal` on the frame) exists but no
//   hardware run proves it yet.
// * D3D12 / Metal: no rule stated. Silent gap, not an invented one.
//
// The D3D11VA decoder pool is sized from these bounds
// (`engine-decode` `d3d11_pool_size`: codec refs + channel + render-held +
// output queue + embedder-held, floored at 6): `FRAME_CHANNEL_DEPTH` feeds the formula's queue term, so the
// two crates share the value through the decode-side constant and the
// `pool_inputs_match_channel_bounds` test pins them together. `OutputQueue`
// evicts the oldest frame when full, so it never pins more than its capacity.

/// Depth of the decode→render frame channel. Must equal
/// `engine_decode::decoder::D3D11_OUTPUT_QUEUE_DEPTH` (pool-formula input).
pub(crate) const FRAME_CHANNEL_DEPTH: usize = 8;

/// Capacity of the render→caller output queue (evict-oldest when full).
pub(crate) const OUTPUT_QUEUE_DEPTH: usize = 3;

// ── Command / message types ────────────────────────────────────────────────

/// Commands sent from the caller thread to the decode thread.
pub(crate) enum PlaybackCommand {
    /// Seek to a target position (microseconds). The decode thread seeks the
    /// underlying source, then pushes a `SeekFlush` marker.
    Seek { target_us: i64 },
    /// Stop the session. Both threads exit after draining pending work.
    Shutdown,
}

/// Clamp an absolute seek target (seconds) to the playable range, in
/// microseconds. Mirrors mpv: the reported playback position is clamped to
/// `[0, length]` (`get_playback_time`, `playloop.c:573-586`) and negative
/// targets clamp to 0 (`cmd_seek`, `command.c:5986-6025`). When the duration is
/// unknown the target is only clamped below 0; the demuxer clamps within its
/// own range either way.
pub(crate) fn clamp_seek_us(seconds: f64, duration_us: Option<i64>) -> i64 {
    let target_us = (seconds.max(0.0) * 1_000_000.0) as i64;
    match duration_us {
        Some(dur) if dur > 0 => target_us.min(dur),
        _ => target_us,
    }
}

/// Messages on the decode→render FIFO channel. `SeekFlush` must arrive before
/// any post-seek frame so the render thread can discard pre-seek frames in
/// order. `EndOfStream` is FIFO after the last frame so the render thread can
/// emit `Ended`/`EndOfFile` only once every frame has been presented (mpv
/// `STATUS_DRAINING` → `STATUS_EOF`, `player/video.c:1092-1121`).
enum FrameMsg {
    Frame(HwFrame),
    SeekFlush,
    EndOfStream,
}

/// A processed frame ready for the caller, plus the hook that releases its GPU
/// resources. The closure runs **on the render thread** when the frame is
/// recycled (via the C `EngineFrame`'s drop) or at shutdown.
pub(crate) struct OutputFrame {
    /// Raw native texture handle handed to the C consumer.
    pub(crate) native_handle: *mut c_void,
    /// Frame width in pixels.
    pub(crate) width: u32,
    /// Frame height in pixels.
    pub(crate) height: u32,
    /// Presentation timestamp in seconds.
    pub(crate) pts_seconds: f64,
    /// Source colour metadata (`AVCOL_*` values + HDR10), cloned from the
    /// decoded [`HwFrame`]. Surfaced per-frame via the `engine_frame_color_*`
    /// getters so the embedder samples the texture with confidence.
    pub(crate) color: ColorMetadata,
    /// Visible crop insets (`AVFrame.crop_*`), cloned from the decoded
    /// [`HwFrame`]. Surfaced per-frame via the `engine_frame_crop_*`
    /// getters so the embedder presents the visible rect.
    pub(crate) crop: CropRect,
    /// Display orientation (displaymatrix side data), cloned from the
    /// decoded [`HwFrame`]. Surfaced via `engine_frame_rotation_degrees`
    /// and `engine_frame_flip_vertical`.
    pub(crate) orientation: FrameOrientation,
    /// Sample aspect ratio, cloned from the decoded [`HwFrame`]. `(0, 0)`
    /// means unspecified (present at container dims). Read by the D3D11
    /// present tail (`present_d3d11_frame_internal` in `ffi/src/lib.rs`) to
    /// size the DAR-correct content rect, and by `engine_acquire_frame` into
    /// the opaque [`EngineFrame`](crate::EngineFrame) SAR pair; the Tier-2
    /// upload arms read it off the `HwFrame`, never the `CpuFrame` (pixels
    /// only).
    pub(crate) sar: SampleAspectRatio,
    /// Imported D3D11 frame (texture + slice + pool-slot guard), present only
    /// on the D3D11VA path. Held here so the texture outlives the queue and
    /// is still alive when `engine_d3d11_present_frame` runs; drops (COM
    /// release, thread-safe) wherever the `OutputFrame` itself drops.
    pub(crate) d3d_frame: Option<D3dFrame>,
    /// Runs exactly once, on the render thread, to free the backing texture
    /// (e.g. return the pl_tex to libplacebo's pool).
    pub(crate) recycle_drop: Option<Box<dyn FnOnce() + Send>>,
}

// SAFETY: every field is safe to move across threads. `native_handle` is an
// opaque value the consumer never dereferences (its backing texture is freed
// only inside `recycle_drop`); `d3d_frame` is itself `Send` (its COM handles
// are free-threaded `AddRef`/`Release` wrappers and `source_guard` is
// `Send + Sync`); `recycle_drop` is a `Send` closure. The closure normally
// runs on the render thread (`recycle`, queue eviction, shutdown drain); when
// the session is already gone it is dropped unrun on whatever thread owns the
// frame — dropping a `Send` closure is safe (only the GPU backing is lost,
// never safety).
unsafe impl Send for OutputFrame {}

// ── Output queue (bounded, evict-oldest) ────────────────────────────────────

/// Bounded queue of [`OutputFrame`]s with mpv-style semantics: when full, the
/// **oldest** frame is evicted (dropped) so the caller always receives the
/// freshest frame.
///
/// Pushes happen on the render thread (where eviction drops also run); pops
/// happen on the caller thread via `engine_acquire_frame`.
pub(crate) struct OutputQueue {
    inner: Mutex<VecDeque<OutputFrame>>,
    capacity: usize,
}

impl OutputQueue {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
            capacity: capacity.max(1),
        }
    }

    /// Push a frame, evicting the oldest when full. Evicted frames are dropped
    /// here, which runs their `recycle_drop` closure on the calling (render)
    /// thread.
    pub(crate) fn push(&self, frame: OutputFrame) {
        let mut q = self.inner.lock();
        if q.len() >= self.capacity {
            if let Some(evicted) = q.pop_front() {
                if let Some(drop_fn) = evicted.recycle_drop {
                    drop_fn();
                }
            }
        }
        q.push_back(frame);
    }

    /// Pop the oldest frame, or `None` when empty. The returned frame's
    /// resources are NOT freed here — the caller owns them until release.
    pub(crate) fn pop(&self) -> Option<OutputFrame> {
        self.inner.lock().pop_front()
    }

    /// Number of frames currently buffered.
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().len()
    }

    /// Drain every buffered frame, running its `recycle_drop` closure. Must be
    /// called on the render thread during shutdown.
    pub(crate) fn clear_and_drop(&self) {
        let mut q = self.inner.lock();
        while let Some(frame) = q.pop_front() {
            if let Some(drop_fn) = frame.recycle_drop {
                drop_fn();
            }
        }
    }
}

// ── Shared state ────────────────────────────────────────────────────────────

/// State read and written by the caller thread and both worker threads.
struct Shared {
    /// Master gate: both worker loops block while `false` (paused / not yet
    /// started). Set by `engine_play` / `engine_pause`.
    playing: AtomicBool,
    /// Shutdown signal; threads check this every iteration and on wake.
    shutdown: AtomicBool,
    /// Playback state machine (single source of truth for the C API).
    state: Arc<Mutex<PlaybackState>>,
    /// Where worker threads publish engine events.
    event_bus: Arc<EventBus>,
    /// Most recent seek target (µs), read by the render thread to report
    /// `SeekComplete` with the requested position.
    seek_target_us: AtomicI64,
    /// A seek has been issued but its flush marker has not yet been processed
    /// (`engine_seek` sets it; `handle_seek_flush` clears it). While set, the
    /// render thread must not pace pre-seek frames against the frozen clock —
    /// the decode thread races up to `CAP` frames ahead, so a pre-seek frame
    /// can carry a PTS beyond the seek target and would otherwise be paced
    /// forever (the clock never advances to it), stalling the render thread
    /// and deadlocking the blocking `SeekFlush` send in `do_seek`.
    seek_in_flight: AtomicBool,
    /// Master playback clock, driven by the C layer (`engine_play`/`pause`/
    /// `seek`). The render thread paces frame presentation against it, the
    /// same way mpv's VO thread paces against `mp_time`/the master clock.
    clock: Arc<MediaClock>,
    /// Property observation registry (mpv `mpv_observe_property` analog). The
    /// render thread flushes changed properties on every tick; the C layer
    /// flushes on state transitions. `duration_us` is duplicated here so the
    /// render thread can compute values without owning the session.
    properties: Arc<Mutex<PropertyRegistry>>,
    duration_us: Option<i64>,
    /// Mutable playback parameters (volume, speed, mute).
    /// Written by the C layer via `engine_set_property`; read by the render
    /// thread for property observation flushes.
    params: Arc<Mutex<PlaybackParams>>,
}

// ── Decode source ───────────────────────────────────────────────────────────

/// Anything that can produce decoded frames and seek. The default
/// implementation wraps [`VideoDecoder`]; tests substitute a channel-backed
/// source.
pub(crate) trait DecodeSource {
    /// Decode and return the next frame. `Ok(None)` means end-of-stream
    /// (drained); the source must remain seekable afterwards.
    fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError>;

    /// Seek to `target_us` microseconds from the start. The next
    /// [`next_frame`](DecodeSource::next_frame) call decodes from the target.
    fn seek(&mut self, target_us: i64) -> Result<(), DecodeError>;
}

/// Production [`DecodeSource`]: FFmpeg demux/decode via [`VideoDecoder`].
pub(crate) struct DecoderSource(pub(crate) VideoDecoder);

impl DecodeSource for DecoderSource {
    fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
        self.0.decode_one_frame()
    }

    fn seek(&mut self, target_us: i64) -> Result<(), DecodeError> {
        self.0.seek(target_us)
    }
}

// ── Audio source ──────────────────────────────────────────────────────────

// Audio frames drained per decode-loop iteration (before the one video
// frame). Four AAC frames (~4 × 1024 samples ≈ 85 ms @ 48 kHz) keep the
// sink fed without letting an audio backlog stall video. The bound is a
// pacing constant, not a capacity: unwritten frames stay staged in the
// pump's PTS queue for the next iteration.
pub(crate) const AUDIO_FRAMES_PER_TICK: usize = 4;

/// Anything that can produce decoded audio frames and seek: the audio mirror
/// of [`DecodeSource`]. Decoded on the same decode thread (docs/04 S10 — no
/// new threads); tests substitute a channel-backed source.
pub(crate) trait AudioDecodeSource {
    /// Decode and return the next audio frame. `Ok(None)` means end-of-stream
    /// (drained); the source must remain seekable afterwards.
    fn next_audio_frame(&mut self) -> Result<Option<AudioFrame>, DecodeError>;

    /// Seek to `target_us` microseconds from the start. The next
    /// [`next_audio_frame`](AudioDecodeSource::next_audio_frame) call decodes
    /// from the target.
    fn seek(&mut self, target_us: i64) -> Result<(), DecodeError>;
}

/// Production [`AudioDecodeSource`]: FFmpeg demux/decode via [`AudioDecoder`]
/// (mpv `audio/decode/ad_lavc.c:183-207` send-packet / receive-frame loop).
pub(crate) struct AudioDecoderSource(pub(crate) AudioDecoder);

impl AudioDecodeSource for AudioDecoderSource {
    fn next_audio_frame(&mut self) -> Result<Option<AudioFrame>, DecodeError> {
        self.0.decode_one_frame()
    }

    fn seek(&mut self, target_us: i64) -> Result<(), DecodeError> {
        self.0.seek(target_us)
    }
}

// ── Tier-3 CPU-present sink: pure probe + mapping (docs/29 §2a) ─────────────
//
// Render-side tier probe + pure argument mapping for the Tier-3 dispatch in
// `Renderer::render_software` below. This is the sink-side slot beside the
// decode-side Tier-0→Tier-1→Tier-2 probe order (`ffi/src/lib.rs`
// `DecodeTier`, docs/14 §7 — that file is a sequenced hotspot owned by
// another agent, so the decode order itself is untouched here): an attached
// GPU pipeline takes the Tier-2 upload; otherwise an attached Tier-3
// presenter takes the CPU sink; otherwise the legacy passthrough. Order =
// fastest correct path first (docs/14 §7 shape).
//
// Module level (not in `impl Renderer`): Rust forbids enums in `impl`
// blocks. The engage methods that consume these live in the `impl` below.
//
// Gating: the pure helpers compile under `any(test, feature =
// "cpu-present")` so the headless suite pins them on every config while
// default lib builds stay warning-free. The presenter slot, the engage path,
// and the materialisation (in the `impl` below) compile only under
// `cpu-present` (default OFF). Without the feature (or without an attached
// presenter) `render_software` behaves exactly as before.

/// Render-side sink tier for a CPU-bound frame: which exit of the
/// `render_software` dispatch takes it. Complement to the decode-side
/// `DecodeTier` — this enumerates *sinks*, not decoders.
#[cfg(any(test, feature = "cpu-present"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PresentTier {
    /// GPU upload tail (`render_software_upload`) — needs an attached
    /// pipeline (Tier-2 decode feeding a GPU sink, docs/14 §6).
    GpuUpload,
    /// CPU present (`CpuPresenter::present_nv12` / `present_p010`) — needs
    /// an attached Tier-3 presenter and no GPU pipeline (docs/29 §2a).
    CpuPresent,
    /// Legacy CPU passthrough payload (no GPU path at all).
    Passthrough,
}

/// Select the sink tier for a software/CPU-bound frame.
///
/// Pure — pinned headlessly below on every config (docs/29 §5.4 analog).
/// `has_pipeline` wins over `has_cpu_presenter`: a machine with a GPU
/// path never sinks to the CPU presenter.
#[cfg(any(test, feature = "cpu-present"))]
pub(crate) fn probe_present_tier(has_pipeline: bool, has_cpu_presenter: bool) -> PresentTier {
    if has_pipeline {
        PresentTier::GpuUpload
    } else if has_cpu_presenter {
        PresentTier::CpuPresent
    } else {
        PresentTier::Passthrough
    }
}

/// Tier-3 pixel-format selector: the `CpuFrame` integer format mapped to
/// the present-side converter entry. v1 gate mirrors the `CpuFrame`
/// contract (NV12/P010 only, docs/14 §5); anything else fails closed as
/// `InteropError` (the Tier-2-fallthrough spelling), never silent.
#[cfg(any(test, feature = "cpu-present"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier3Format {
    Nv12,
    P010,
}

/// Map a `CpuFrame` `pix_fmt` to the Tier-3 converter entry. Pure —
/// pinned headlessly below on every config.
#[cfg(any(test, feature = "cpu-present"))]
pub(crate) fn tier3_upload_format(pix_fmt: i32) -> Result<Tier3Format, EngineError> {
    if pix_fmt == engine_decode::CpuFrame::PIX_FMT_NV12 {
        Ok(Tier3Format::Nv12)
    } else if pix_fmt == engine_decode::CpuFrame::PIX_FMT_P010 {
        Ok(Tier3Format::P010)
    } else {
        Err(EngineError::InteropError(format!(
            "Tier-3 CPU present: unsupported pixel format {pix_fmt} (v1: NV12/P010 only)"
        )))
    }
}

/// Tier-3 present argument mapping: `CpuFrame` planes/strides/dims → the
/// present-side `present_nv12` / `present_p010` entries (docs/29 §2a).
///
/// Returns `(y_plane, y_stride, uv_plane, uv_stride, width, height)` —
/// strides pass through verbatim (decoder padding preserved; the
/// converter never assumes `stride == width * bpp`). Pure — pinned
/// headlessly below on every config.
#[cfg(any(test, feature = "cpu-present"))]
pub(crate) fn tier3_present_args(
    cpu: &engine_decode::CpuFrame,
) -> (&[u8], usize, &[u8], usize, u32, u32) {
    (
        cpu.planes[0].as_slice(),
        cpu.strides[0],
        cpu.planes[1].as_slice(),
        cpu.strides[1],
        cpu.width,
        cpu.height,
    )
}

// ── Renderer ────────────────────────────────────────────────────────────────

/// Turns a decoded [`HwFrame`] into an [`OutputFrame`]. Owned by the render
/// thread; in a libplacebo build it holds the pipeline, so the pipeline is
/// dropped on the render thread at shutdown.
pub(crate) struct Renderer {
    /// libplacebo render pipeline + owning Vulkan device. Moved into the
    /// render thread by `engine_play`; dropped there on shutdown.
    #[cfg(feature = "libplacebo")]
    pipeline: Option<Box<crate::RenderPipelineHandle>>,
    /// Windows D3D11 shared device, moved into the render thread at spawn
    /// (mirrors `attach_pipeline`). The `render_d3d11va` arm imports through
    /// it; `None` off the D3D11 path. `D3dDevice` is `Clone` (COM AddRef),
    /// so the `EngineCtx` copy stays alive independently.
    d3d11_device: Option<D3dDevice>,
    /// Windows D3D12 wrapped device, moved into the render thread at spawn
    /// (mirrors `attach_d3d11_device`). The `render_d3d11va` D3D12 Tier-1
    /// arm uploads through it; `None` off the D3D12 path. `D3d12Device` is
    /// `Clone` (COM AddRef), so the `EngineCtx` copy stays alive
    /// independently. `allow(dead_code)`: on configs without the D3D12
    /// Tier-1 arm the field is written but never read — same convention as
    /// the `EngineCtx` device fields.
    #[allow(dead_code)]
    d3d12_device: Option<D3d12Device>,
    /// macOS Metal device, moved into the render thread at spawn (mirrors
    /// `attach_d3d11_device`). The `render_videotoolbox` arm imports through
    /// it; `None` off the VideoToolbox path. `MetalDevice` is `Send + Sync`,
    /// so sharing it here is thread-safe. Always `None` until the Phase-3
    /// `engine_metal_wrap_device` spawn wiring lands (see
    /// `attach_metal_device`) — until then VT frames fail clean, never silent.
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only field; compiled out on Linux.
    #[cfg(target_os = "macos")]
    metal_device: Option<MetalDevice>,
    /// Tier-3 CPU presenter, moved into the render thread at spawn (mirrors
    /// `attach_pipeline`). The `render_software` Tier-3 branch presents
    /// through it when no GPU pipeline took the frame (docs/29 §2a); `None`
    /// on every config until the Mode-B window wiring in `ffi/src/lib.rs`
    /// (sequenced hotspot, no call site yet) attaches one — until then
    /// software frames without a pipeline keep the legacy CPU passthrough
    /// below, never silent.
    ///
    /// Feature-gated on `cpu-present` (default OFF, so stub builds never
    /// link `softbuffer`): the whole Tier-3 branch compiles out without it.
    #[cfg(feature = "cpu-present")]
    cpu_presenter: Option<engine_present::CpuPresenter>,
    /// Warn about the software passthrough at most once.
    warned_software: bool,
}

impl Renderer {
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(feature = "libplacebo")]
            pipeline: None,
            d3d11_device: None,
            d3d12_device: None,
            #[cfg(target_os = "macos")]
            metal_device: None,
            #[cfg(feature = "cpu-present")]
            cpu_presenter: None,
            warned_software: false,
        }
    }

    /// Attach the render pipeline created by `engine_init_renderer`. Called
    /// once when the threads spawn.
    #[cfg(feature = "libplacebo")]
    pub(crate) fn attach_pipeline(&mut self, pipeline: Option<Box<crate::RenderPipelineHandle>>) {
        self.pipeline = pipeline;
    }

    /// Attach the shared D3D11 device (cloned at spawn; the context copy
    /// stays alive). Called once when the threads spawn.
    pub(crate) fn attach_d3d11_device(&mut self, device: Option<D3dDevice>) {
        self.d3d11_device = device;
    }

    /// Attach the wrapped D3D12 device (cloned at spawn; the context copy
    /// stays alive). Called once when the threads spawn, mirroring
    /// `attach_d3d11_device`.
    pub(crate) fn attach_d3d12_device(&mut self, device: Option<D3d12Device>) {
        self.d3d12_device = device;
    }

    /// Attach the shared Metal device (Phase-3 follow-up wires
    /// `engine_metal_wrap_device` through at spawn, mirroring the D3D11
    /// path in `ffi/src/lib.rs`). Called once when the threads spawn.
    /// Until then the field stays `None` and VideoToolbox frames fail clean
    /// (never silent).
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only; compiled out on Linux.
    /// `allow(dead_code)`: no `lib.rs` call site exists yet (that wiring is
    /// the Phase-3 step) — remove the attribute when the spawn call lands.
    #[cfg(target_os = "macos")]
    #[allow(dead_code)]
    pub(crate) fn attach_metal_device(&mut self, device: Option<MetalDevice>) {
        self.metal_device = device;
    }

    /// Attach the Tier-3 CPU presenter (moved into the render thread at
    /// spawn, mirroring `attach_pipeline`). Called once when the threads
    /// spawn — the future Mode-B window wiring in `ffi/src/lib.rs` owns the
    /// call site (sequenced hotspot); until it lands the slot stays `None`
    /// and the Tier-3 branch below stays unreachable, so software frames
    /// without a GPU pipeline keep the legacy passthrough exactly as before.
    ///
    /// `allow(dead_code)`: no `lib.rs` call site exists yet (same convention
    /// as `attach_metal_device`) — remove the attribute when the spawn call
    /// lands.
    #[cfg(feature = "cpu-present")]
    #[allow(dead_code)]
    pub(crate) fn attach_cpu_presenter(&mut self, presenter: Option<engine_present::CpuPresenter>) {
        self.cpu_presenter = presenter;
    }

    fn render_frame(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        // Dispatch by `matches!` (which does not borrow) so `frame` can move
        // into the per-surface renderer.
        if matches!(
            frame.handle,
            engine_decode::HwSurfaceHandle::Software { .. }
        ) {
            return self.render_software(frame);
        }
        // `D3d11va` exists only on Windows (per-OS handle gating in
        // `decode/src/hw_frame.rs`, same as `Vaapi` on Linux).
        #[cfg(target_os = "windows")]
        if matches!(frame.handle, engine_decode::HwSurfaceHandle::D3d11va { .. }) {
            return self.render_d3d11va(frame);
        }
        #[cfg(all(
            feature = "linux-vaapi-vulkan",
            feature = "libplacebo",
            target_os = "linux"
        ))]
        {
            if matches!(frame.handle, engine_decode::HwSurfaceHandle::Vaapi { .. }) {
                return self.render_vaapi(frame);
            }
        }
        #[cfg(all(
            feature = "linux-nvdec-vulkan",
            feature = "libplacebo",
            target_os = "linux"
        ))]
        {
            if matches!(frame.handle, engine_decode::HwSurfaceHandle::Nvdec { .. }) {
                return self.render_nvdec(frame);
            }
        }
        // `VideoToolbox` exists only on macOS (per-OS handle gating in
        // `decode/src/hw_frame.rs`, same as `Vaapi`/`Nvdec` on Linux and
        // `D3d11va` on Windows).
        //
        // COMPILE-UNVERIFIABLE-HERE: macOS-only arm; the Linux VM compiles
        // it out entirely. macOS CI must check it.
        #[cfg(target_os = "macos")]
        if matches!(
            frame.handle,
            engine_decode::HwSurfaceHandle::VideoToolbox { .. }
        ) {
            return self.render_videotoolbox(frame);
        }
        Err(EngineError::InvalidState(format!(
            "unsupported surface type {:?}",
            frame.handle
        )))
    }

    /// VA-API → Vulkan → libplacebo path (Linux, both features on). The DMA-BUF
    /// import is zero-copy; the libplacebo `RenderOutput` is returned and freed
    /// on the render thread.
    #[cfg(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    fn render_vaapi(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        let pipeline = self.pipeline.as_mut().ok_or_else(|| {
            EngineError::InvalidState(
                "VAAPI frame but no render pipeline — call engine_init_renderer first".into(),
            )
        })?;

        let params = engine_render::RenderParams {
            output_width: frame.width,
            output_height: frame.height,
            color: frame.color_metadata.clone(),
            hdr_tonemapping: false,
            deband: true,
            scale_filter: String::new(),
        };

        // Tier-1 middle slot (docs/14 §7 rule 2): a failed zero-copy import
        // falls back per-frame to readback + software upload on the same
        // render thread (§8 — blocking calls stay here, no new threads).
        // The fallback stays silent: `tracing::debug` only, never a bus
        // warning (docs/14 §10.5). Readback errors propagate as `Err` into
        // the existing warned-once render-loop path — no new warning state.
        let vk_frame = match engine_interop::linux_vaapi_vulkan::import_vaapi_to_vulkan(
            &frame,
            &pipeline.device,
        ) {
            Ok(vk_frame) => vk_frame,
            Err(import_err) => {
                tracing::debug!(
                    error = %import_err,
                    "vaapi zero-copy import failed; falling back to readback upload"
                );
                let cpu = engine_interop::linux_vaapi_vulkan::readback_vaapi_to_cpu(&frame)
                    .map_err(EngineError::from)?;
                let out = pipeline
                    .pipeline
                    .render_software_upload(&cpu, &params)
                    .map_err(|e| EngineError::GpuError {
                        backend: "render".into(),
                        msg: e.to_string(),
                    })?;
                return Ok(OutputFrame {
                    native_handle: out.vk_image as *mut c_void,
                    width: out.width,
                    height: out.height,
                    pts_seconds: frame.pts_seconds(),
                    color: frame.color_metadata.clone(),
                    crop: frame.crop,
                    orientation: frame.orientation,
                    sar: frame.sar,
                    d3d_frame: None,
                    recycle_drop: Some(Box::new(move || drop(out))),
                });
            }
        };

        // `vk_frame` drops here, before `frame` returns its surface to the
        // decoder pool — the DMA-BUF fd chain must outlive the import.
        let out =
            pipeline
                .pipeline
                .render(&vk_frame, &params)
                .map_err(|e| EngineError::GpuError {
                    backend: "render".into(),
                    msg: e.to_string(),
                })?;

        Ok(OutputFrame {
            native_handle: out.vk_image as *mut c_void,
            width: out.width,
            height: out.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: None,
            recycle_drop: Some(Box::new(move || drop(out))),
        })
    }

    /// NVDEC → Vulkan → libplacebo path (Linux, both features on). Tier 0 is
    /// the CUDA-external-memory import with the decode-provided plane layout
    /// (`HwFrame::nvdec_layout` — chroma pointer, device pitches, pixel
    /// format, CUDA context; mpv `video/out/hwdec/hwdec_cuda.c:238-283`
    /// `mapper_map`); Tier 1 is the synchronous `cuMemcpy2D` readback arm
    /// (mpv `hwdec_cuda.c:260`) into the shared `render_software_upload`
    /// tail — the same entry point as [`render_vaapi`](Self::render_vaapi)
    /// and Tier 2 (docs/14 §4d, §6: Tier 1 and Tier 2 differ only in where
    /// the bytes came from).
    ///
    /// Tier-1 middle slot (docs/14 §7 rule 2), same shape as `render_vaapi`:
    /// a failed zero-copy import falls back per-frame to readback + software
    /// upload on the same render thread (§8 — blocking calls stay here, no
    /// new threads). The fallback stays silent: `tracing::debug` only, never
    /// a bus warning (docs/14 §10.5). Readback errors propagate as `Err` into
    /// the existing warned-once render-loop path — no new warning state.
    ///
    /// Without the decode-owned layout neither tier can run (both need the
    /// chroma pointer, pitches, and context — the plain entries fail closed
    /// rather than guess), so a layout failure returns before touching the
    /// driver or device.
    #[cfg(all(
        feature = "linux-nvdec-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    fn render_nvdec(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        let pipeline = self.pipeline.as_mut().ok_or_else(|| {
            EngineError::InvalidState(
                "NVDEC frame but no render pipeline — call engine_init_renderer first".into(),
            )
        })?;

        let params = engine_render::RenderParams {
            output_width: frame.width,
            output_height: frame.height,
            color: frame.color_metadata.clone(),
            hdr_tonemapping: false,
            deband: true,
            scale_filter: String::new(),
        };

        let layout = frame.nvdec_layout().map_err(EngineError::from)?;
        let rb_layout = engine_interop::linux_nvdec_vulkan::NvdecReadbackLayout {
            pix_fmt: layout.pix_fmt,
            chroma_device_ptr: layout.chroma_device_ptr,
            src_pitches: layout.src_pitches,
            cuda_context: layout.cuda_context,
        };

        let vk_frame = engine_interop::linux_nvdec_vulkan::import_nvdec_to_vulkan_with_layout(
            &frame,
            &pipeline.device,
            &rb_layout,
        );
        let vk_frame = match vk_frame {
            Ok(vk_frame) => vk_frame,
            Err(import_err) => {
                tracing::debug!(
                    error = %import_err,
                    "nvdec zero-copy import failed; falling back to readback upload"
                );
                let cpu = engine_interop::linux_nvdec_vulkan::readback_nvdec_to_cpu_with_layout(
                    &frame, &rb_layout,
                )
                .map_err(EngineError::from)?;
                let out = pipeline
                    .pipeline
                    .render_software_upload(&cpu, &params)
                    .map_err(|e| EngineError::GpuError {
                        backend: "render".into(),
                        msg: e.to_string(),
                    })?;
                return Ok(OutputFrame {
                    native_handle: out.vk_image as *mut c_void,
                    width: out.width,
                    height: out.height,
                    pts_seconds: frame.pts_seconds(),
                    color: frame.color_metadata.clone(),
                    crop: frame.crop,
                    orientation: frame.orientation,
                    sar: frame.sar,
                    d3d_frame: None,
                    recycle_drop: Some(Box::new(move || drop(out))),
                });
            }
        };

        // `vk_frame` drops here, before `frame` returns its surface to the
        // decoder pool — the CUDA/Vulkan handle chain must outlive the import.
        let out =
            pipeline
                .pipeline
                .render(&vk_frame, &params)
                .map_err(|e| EngineError::GpuError {
                    backend: "render".into(),
                    msg: e.to_string(),
                })?;

        Ok(OutputFrame {
            native_handle: out.vk_image as *mut c_void,
            width: out.width,
            height: out.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: None,
            recycle_drop: Some(Box::new(move || drop(out))),
        })
    }

    /// D3D11VA → D3D11 (Windows + `d3d11` feature). Tier 0 is the zero-copy
    /// native import: the import `AddRef`s the decoder texture and the
    /// resulting [`D3dFrame`] rides in the [`OutputFrame`] until release, so
    /// the pool slot stays pinned exactly as long as the texture is reachable
    /// (mpv `video/out/d3d11/hwdec_d3d11va.c:247-282`; docs/19 §1d).
    ///
    /// Tier 1 (docs/14 §7 rule 2): when the native import fails with a
    /// stageable error (see `should_stage_after_import_error` — share,
    /// format, and other row-scoped failures), the frame falls back
    /// per-frame to staging readback + `UpdateSubresource` re-upload on the
    /// same render thread (§8 — blocking calls stay here, no new threads).
    /// Non-stageable import errors (wrong handle kind, not-compiled) return
    /// unchanged. The fallback stays silent: `tracing::debug` only, never a
    /// bus warning (docs/14 §10.5). Readback/upload errors propagate as `Err`
    /// into the existing warned-once render-loop path — no new warning state.
    ///
    /// The re-uploaded frame flows through the SAME `OutputFrame` /
    /// `D3dFrame` / present tail as native (single construction below — no
    /// second present tail): the upload texture is single-slice at container
    /// dims with the same per-plane SRVs, so the converter `blt` and the
    /// embedder sample it identically.
    ///
    /// Probing note: prober selection stays VAAPI-only for now (a later
    /// step). The trigger that future D3D prober will use is the per-codec
    /// Tier-1 pin: repeated per-frame stage engagements on one codec (or an
    /// explicit Tier-1 force for the Pixel-2 run) promote the codec to open
    /// Tier-1-first; this branch stays per-frame regardless, so a pinned
    /// Tier-1 codec and an unpinned one take the same code path here.
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    fn render_d3d11va(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        // D3D12 v1 (2026-10-12 decision): a context carrying the wrapped
        // D3D12 device takes the Tier-1-only path below — no native import,
        // no readback heap, no native decode interop. A D3D11 context falls
        // through to the Tier-0/1 shape that follows.
        #[cfg(feature = "d3d12")]
        if let Some(d3d12) = self.d3d12_device.clone() {
            return self.render_d3d11va_to_d3d12(frame, &d3d12);
        }

        let device = self.d3d11_device.as_ref().ok_or_else(|| {
            EngineError::InvalidState(
                "D3D11VA frame but no shared device — engine_create(D3D11) was not used".into(),
            )
        })?;

        let d3d_frame =
            match engine_interop::windows_d3d11va_d3d::import_d3d11va_to_d3d(&frame, device) {
                Ok(native) => native,
                Err(import_err) => {
                    if !engine_interop::windows_d3d11va_d3d::should_stage_after_import_error(
                        &import_err,
                    ) {
                        return Err(EngineError::from(import_err));
                    }
                    tracing::debug!(
                        error = %import_err,
                        "d3d11va zero-copy import failed; falling back to staging readback upload"
                    );
                    let cpu = engine_interop::windows_d3d11va_d3d::readback_d3d11va_to_cpu(
                        &frame, device,
                    )
                    .map_err(EngineError::from)?;
                    // `frame` (and its decoder-pool surface) releases when it
                    // drops at function end — the synchronous copy above already
                    // holds no reference, so Tier 1 pins the slot for less time
                    // than Tier 0 holds the import (docs/14 §5).
                    D3dFrame::upload_cpu_frame(device, &cpu).map_err(EngineError::from)?
                }
            };

        Ok(OutputFrame {
            native_handle: d3d_frame.resource_ptr,
            width: d3d_frame.width,
            height: d3d_frame.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: Some(d3d_frame),
            // No closure needed: the `d3d_frame` field drops (COM release,
            // thread-safe) with the `OutputFrame` wherever that happens.
            recycle_drop: None,
        })
    }

    /// D3D11VA → D3D12 (Windows + `d3d11` + `d3d12` features, D3D12 device
    /// attached). Tier 1 only — there is no native D3D12 decode interop in
    /// v1 (2026-10-12 decision): D3D11 staging readback
    /// (`readback_d3d11va_to_cpu`) → `CpuFrame` → committed-resource upload
    /// (`D3dFrame::upload_cpu_frame_d3d12`), all on the same render thread
    /// (§8 — blocking calls stay here, no new threads). No D3D12 readback
    /// heap (docs/14 §4b).
    ///
    /// Same warning discipline as the arms above (docs/14 §10.5): no bus
    /// warning here — readback/upload errors propagate as `Err` into the
    /// existing warned-once render-loop path, so no new warning state. The
    /// uploaded frame flows through the same `OutputFrame` / `D3dFrame`
    /// shape as native (single construction below): the upload resource is
    /// single-slice at container dims, and `native_handle` is the borrowed
    /// `ID3D12Resource *` view the embedder samples (docs/24 §2.1).
    ///
    /// `frame` (and its decoder-pool surface) releases when it drops at
    /// function end — the synchronous readback + upload above already hold
    /// no reference, so Tier 1 pins the slot for less time than a native
    /// import would hold it (docs/14 §5).
    ///
    /// Box-gated: the baseline box has no D3D12 (docs/20 §5.4), so this arm
    /// is compile-checked only (msvc target) until a newer-than-HD2500
    /// Windows box runs it. Nothing here is validated or profiled on Linux.
    #[cfg(all(target_os = "windows", feature = "d3d11", feature = "d3d12"))]
    fn render_d3d11va_to_d3d12(
        &mut self,
        frame: HwFrame,
        d3d12: &D3d12Device,
    ) -> Result<OutputFrame, EngineError> {
        let d3d11 = self.d3d11_device.as_ref().ok_or_else(|| {
            EngineError::InvalidState(
                "D3D11VA frame on a D3D12 context but no shared D3D11 device for staging readback"
                    .into(),
            )
        })?;
        let cpu = engine_interop::windows_d3d11va_d3d::readback_d3d11va_to_cpu(&frame, d3d11)
            .map_err(EngineError::from)?;
        let d3d_frame = D3dFrame::upload_cpu_frame_d3d12(d3d12, &cpu).map_err(EngineError::from)?;

        Ok(OutputFrame {
            native_handle: d3d_frame.resource_ptr,
            width: d3d_frame.width,
            height: d3d_frame.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: Some(d3d_frame),
            // No closure needed: the `d3d_frame` field drops (COM release,
            // thread-safe) with the `OutputFrame` wherever that happens.
            recycle_drop: None,
        })
    }

    /// D3D11VA frames on Windows builds without the `d3d11` feature cannot
    /// be presented yet (same dual-definition pattern as `render_vaapi`).
    #[cfg(all(target_os = "windows", not(feature = "d3d11")))]
    fn render_d3d11va(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        let _ = frame;
        Err(EngineError::InteropError(
            "D3D11VA rendering requires Windows + the 'd3d11' feature".into(),
        ))
    }

    /// VA-API frames on builds without the full render stack (interop +
    /// libplacebo) cannot be presented yet.
    #[cfg(not(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    )))]
    fn render_vaapi(&mut self, _frame: HwFrame) -> Result<OutputFrame, EngineError> {
        Err(EngineError::InteropError(
            "VAAPI→Vulkan rendering requires the 'linux-vaapi-vulkan' + 'libplacebo' features"
                .into(),
        ))
    }

    /// NVDEC frames on builds without the full render stack (interop +
    /// libplacebo) cannot be presented yet (same dual-definition pattern as
    /// `render_vaapi`).
    #[cfg(not(all(
        feature = "linux-nvdec-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    )))]
    fn render_nvdec(&mut self, _frame: HwFrame) -> Result<OutputFrame, EngineError> {
        Err(EngineError::InteropError(
            "NVDEC→Vulkan rendering requires the 'linux-nvdec-vulkan' + 'libplacebo' features"
                .into(),
        ))
    }

    /// VideoToolbox → Metal (macOS). Tier 0 is the zero-copy texture-cache
    /// import (`import_videotoolbox_to_metal`: `CVMetalTextureCache` per
    /// mpv `video/out/hwdec/hwdec_vt_pl.m:118-123` create, `:238-250`
    /// per-plane textures, `:266` get; Mac-box rewrite pending, see
    /// docs/30-hw-decode-apple.md; mpv `video/out/hwdec/hwdec_vt.c:59-140`
    /// map/unmap orchestration via `interop_map`/`interop_unmap`,
    /// `:225` plane-count assert).
    ///
    /// Tier 1 (docs/14 §7 rule 2, §4c): when the import fails, the frame
    /// falls back per-frame to `readback_videotoolbox_to_cpu` (Apple lock
    /// contract: `CVPixelBufferLockBaseAddress(ReadOnly)` blocks until decode
    /// completes — the row's entire sync story, §8 — then per-plane memcpy +
    /// unlock) on the same render thread (no new threads). The fallback stays
    /// silent: `tracing::debug` only, never a bus warning (docs/14 §10.5).
    /// Readback errors propagate as `Err` into the existing warned-once
    /// render-loop path — no new warning state.
    ///
    /// PHASE-3 GAP (explicit): the Metal CPU-upload helper
    /// (`newBufferWithBytes` + blit into the texture-cache-imported texture,
    /// docs/14 §6) lives in the Metal backend crate (`gpu-metal/src/upload.rs`
    /// per §9 steps 5–6) and is WIRED here: a successful readback flows into
    /// [`upload_readback_to_metal`](Self::upload_readback_to_metal) below
    /// (`CpuFrame` pix_fmt gate → `upload_plan_for_frame` → per-plane
    /// `upload_plane_to_texture`). The per-plane calls fail closed until the
    /// Phase-3 device/cache wiring provides live handles, and the
    /// destination-gap terminator names the missing piece — fail-clean into
    /// the warned-once path, never a silently skipped frame. The readback
    /// still runs on hardware: it validates the lock/copy arm end to end
    /// where the stub Tier 0 cannot. Helper ≠ import: the Tier-0
    /// texture-cache import above stays a stub (`NotBuilt`) until the Mac box
    /// lands it (docs/30 §6 row 1); closing the destination gap is a
    /// `gpu-metal`/cache task, and this arm's shape (import → readback →
    /// upload tail) does not change when it lands.
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only (`target_os = "macos"`).
    /// Nothing in this arm compiles on the Linux VM (the `VideoToolbox`
    /// handle variant, the `macos_videotoolbox_metal` module, and the
    /// `metal_device` field are all macOS-gated). macOS CI must run
    /// `cargo check -p engine-ffi` plus the `videotoolbox_*` test below.
    /// The macOS box enables the readback row explicitly with
    /// `--features engine-interop/macos-videotoolbox-metal` (same deliberate
    /// non-coupling as the Windows `d3d11` + `windows-d3d11va-d3d` pair: no
    /// FFI feature implies the FFmpeg-linked row); without it the module
    /// stubs fail loud (`NotBuilt`), never silent.
    #[cfg(target_os = "macos")]
    fn render_videotoolbox(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        let device = self.metal_device.as_ref().ok_or_else(|| {
            EngineError::InvalidState(
                "VideoToolbox frame but no Metal device — engine_metal_wrap_device was not used"
                    .into(),
            )
        })?;

        let metal_frame =
            engine_interop::macos_videotoolbox_metal::import_videotoolbox_to_metal(&frame, device);
        let metal_frame = match metal_frame {
            Ok(metal_frame) => metal_frame,
            Err(import_err) => {
                tracing::debug!(
                    error = %import_err,
                    "videotoolbox zero-copy import failed; falling back to readback upload"
                );
                let cpu =
                    engine_interop::macos_videotoolbox_metal::readback_videotoolbox_to_cpu(&frame)
                        .map_err(EngineError::from)?;
                // `frame` (and its retained `CVPixelBuffer`) releases when it
                // drops at function end — the synchronous lock/copy above
                // already holds no reference, so Tier 1 pins the surface for
                // less time than Tier 0 holds the texture (docs/14 §5).
                return Self::upload_readback_to_metal(&frame, &cpu);
            }
        };

        Ok(OutputFrame {
            native_handle: metal_frame.mtl_texture as *mut c_void,
            width: metal_frame.width,
            height: metal_frame.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: None,
            // No `MetalFrame` field on `OutputFrame`: the retained texture
            // is released when this closure runs wherever the `OutputFrame`
            // itself drops. Tier 0 never succeeds while the import is a
            // stub, so this tail is construction-verified only until Phase 3.
            recycle_drop: Some(Box::new(move || drop(metal_frame))),
        })
    }

    /// Tier-1 VideoToolbox→Metal upload tail (macOS only): owned `CpuFrame`
    /// → per-plane `MTLTexture`s via the Metal upload helper
    /// (`upload_plan_for_frame` + per-plane `upload_plane_to_texture`,
    /// docs/14 §6 and §9 step 6, `gpu-metal/src/upload.rs`).
    ///
    /// Wiring shape (the softbuffer-arm pattern): read the `CpuFrame`, build
    /// an upload plan, call the helper per plane into the cached textures.
    /// The `CpuFrame` pix_fmt gates first (anything outside NV12/P010 is
    /// `UnsupportedFormat` — the Tier-2-fallthrough spelling, docs/14 §4c);
    /// the plan then validates the dims/geometry; each plane's staging length
    /// is re-checked against its `BlitCopy` before the call. Helper errors
    /// propagate as `Err` into the existing warned-once render-loop path — no
    /// new warning state (docs/14 §10.5).
    ///
    /// LIVE-IMPORT GAP (explicit, unchanged): the destination textures live
    /// in the Tier-0 texture cache, whose import is still a stub
    /// (`import_videotoolbox_to_metal` returns `NotBuilt`) — helper ≠ import.
    /// No live device/queue/texture handles exist yet (device wrapper +
    /// cache wiring are Phase-3, docs/30 §6 rows 1/4), so the per-plane calls
    /// below pass nulls, which BOTH helper arms reject via their null guard
    /// before any dereference — fail-clean into the warned-once path, never
    /// silent, never UB (see SAFETY). When the cache wiring lands, only the
    /// three nulls become live handles and the destination-gap terminator
    /// becomes the cached-texture `OutputFrame`; this tail's shape (readback
    /// → plan → helper per plane) does not change.
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only; the Linux VM compiles it out
    /// entirely (same pattern as `render_videotoolbox`). macOS CI must check
    /// it. The Linux-run contract test `metal_upload_helper_nulls_fail_closed`
    /// below pins the exact property this tail relies on (nulls → clean
    /// `Metal` error, never success, never a panic) against the stub arm,
    /// whose signature is identical to the live one.
    #[cfg(target_os = "macos")]
    fn upload_readback_to_metal(
        frame: &HwFrame,
        cpu: &engine_decode::CpuFrame,
    ) -> Result<OutputFrame, EngineError> {
        use engine_gpu_metal::upload::{
            blit_copy_for_plane, upload_plan_for_frame, upload_plane_to_texture, UploadPixelFormat,
        };

        let format = match cpu.pix_fmt {
            engine_decode::CpuFrame::PIX_FMT_NV12 => UploadPixelFormat::Nv12,
            engine_decode::CpuFrame::PIX_FMT_P010 => UploadPixelFormat::P010,
            other => {
                return Err(EngineError::InteropError(format!(
                    "VideoToolbox Tier-1 upload: unsupported pixel format {other} (v1: NV12/P010 only)"
                )));
            }
        };
        let plan =
            upload_plan_for_frame(format, cpu.width, cpu.height).map_err(EngineError::from)?;
        for plane in 0..2 {
            let copy = blit_copy_for_plane(&plan, plane).map_err(EngineError::from)?;
            if cpu.planes[plane].len() != copy.source_bytes_per_image {
                return Err(EngineError::InteropError(format!(
                    "VideoToolbox Tier-1 upload: plane {plane} holds {} bytes, plan stages {}",
                    cpu.planes[plane].len(),
                    copy.source_bytes_per_image
                )));
            }
            // SAFETY: `src` points at `copy.source_bytes_per_image` readable
            // bytes (length-checked just above; the `CpuFrame` outlives the
            // call). `device`/`queue`/`texture` are null — deliberately: no
            // live handles exist yet (see gap note above). Both helper arms
            // null-guard all four pointers before any dereference, so the
            // call fails closed with a diagnostic and performs no Metal work;
            // no UB occurs on any config. Replace the three nulls with the
            // borrowed handles (docs/24 §1.4 borrow rule — never
            // retained/released here) when the device/cache wiring lands.
            unsafe {
                upload_plane_to_texture(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &copy,
                    cpu.planes[plane].as_ptr(),
                )
            }
            .map_err(EngineError::from)?;
        }
        // Destination textures live in the Phase-3 texture cache (Tier-0
        // import, still a stub — helper ≠ import). Without them there is no
        // `MTLTexture` to hand the embedder: fail clean with the precise
        // missing piece named, never a fabricated handle, never silent.
        Err(EngineError::InteropError(format!(
            "VideoToolbox Tier-1 upload: no cached MTLTexture destination for {}x{} frame (Phase-3 texture-cache wiring)",
            frame.width, frame.height
        )))
    }

    // ── Tier-3 engage path (methods; the pure probe + mapping live at ──────
    // module level above `Renderer` — Rust forbids enums in `impl` blocks) ──

    /// Whether a GPU upload pipeline is attached (Tier-2 sink available).
    /// `false` on builds without the render stack (no pipeline field exists).
    #[cfg(feature = "cpu-present")]
    fn gpu_pipeline_attached(&self) -> bool {
        #[cfg(feature = "libplacebo")]
        {
            self.pipeline.is_some()
        }
        #[cfg(not(feature = "libplacebo"))]
        {
            false
        }
    }

    /// Materialise the owned Tier-3 `CpuFrame` from a software frame.
    ///
    /// FFmpeg-linked builds copy the NV12/P010 planes (with native strides)
    /// out of the live `AVFrame`, exactly like the Tier-2 path above. Builds
    /// without FFmpeg decode have no live bytes to copy — fail clean so the
    /// caller falls back to passthrough (same dual-definition pattern as the
    /// `render_vaapi` stub above). The `any(...)` proxy is exact:
    /// `engine-decode/ffmpeg` is enabled in this crate only through
    /// `linux-vaapi-vulkan` / `linux-nvdec-vulkan`.
    #[cfg(all(
        feature = "cpu-present",
        any(feature = "linux-vaapi-vulkan", feature = "linux-nvdec-vulkan")
    ))]
    fn materialize_tier3_cpu(frame: &HwFrame) -> Result<engine_decode::CpuFrame, EngineError> {
        frame.to_cpu_frame().map_err(EngineError::from)
    }

    /// Stub for `cpu-present` builds without FFmpeg decode (mirrors the
    /// `render_vaapi` stub above): no live `AVFrame` exists, so there are no
    /// Tier-3 bytes — fail clean into the passthrough, never silent.
    #[cfg(all(
        feature = "cpu-present",
        not(any(feature = "linux-vaapi-vulkan", feature = "linux-nvdec-vulkan"))
    ))]
    fn materialize_tier3_cpu(frame: &HwFrame) -> Result<engine_decode::CpuFrame, EngineError> {
        let _ = frame;
        Err(EngineError::InteropError(
            "Tier-3 CPU present needs software frame bytes (build without FFmpeg decode)".into(),
        ))
    }

    /// Tier-3 engage attempt: present the software frame through the attached
    /// CPU presenter. `Ok(())` = pixels reached the OS surface (the caller
    /// still queues the passthrough payload below so queue/acquire/release
    /// keep working — single `OutputFrame` construction, no second tail).
    /// `Err` = debug-logged by the caller, which falls back to passthrough:
    /// fail-clean, never a dropped frame, never a bus warning from here (the
    /// render-loop warned-once path covers observability, docs/14 §10.5).
    #[cfg(feature = "cpu-present")]
    fn present_tier3(&mut self, frame: &HwFrame) -> Result<(), EngineError> {
        let presenter = self.cpu_presenter.as_mut().ok_or_else(|| {
            EngineError::InvalidState(
                "Tier-3 CPU present selected but no presenter attached".into(),
            )
        })?;
        let cpu = Self::materialize_tier3_cpu(frame)?;
        let (y_plane, y_stride, uv_plane, uv_stride, width, height) = tier3_present_args(&cpu);
        // `PresentError` has no `EngineError` conversion (no inter-crate
        // edge for a fallback path) — map it at this boundary with the
        // Tier-3 label intact.
        let present = |e: engine_present::PresentError| {
            EngineError::InteropError(format!("Tier-3 CPU present failed: {e}"))
        };
        match tier3_upload_format(cpu.pix_fmt)? {
            Tier3Format::Nv12 => {
                presenter
                    .present_nv12(y_plane, y_stride, uv_plane, uv_stride, width, height)
                    .map_err(present)?;
            }
            Tier3Format::P010 => {
                presenter
                    .present_p010(y_plane, y_stride, uv_plane, uv_stride, width, height)
                    .map_err(present)?;
            }
        }
        tracing::debug!(width, height, "Tier-3 CPU present engaged");
        Ok(())
    }

    /// Software frames: Tier-2 upload when the render stack is present,
    /// CPU passthrough otherwise.
    ///
    /// With `linux-vaapi-vulkan` + `libplacebo` (which implies
    /// `engine-decode/ffmpeg`, so [`HwFrame::to_cpu_frame`] exists) and an
    /// attached pipeline, the software bytes are materialised to a
    /// [`CpuFrame`](engine_decode::CpuFrame) and run through the shared
    /// [`RenderPipeline::render_software_upload`](engine_render::RenderPipeline::render_software_upload)
    /// tail — the same entry point as the Tier-1 per-frame fallback in
    /// [`render_vaapi`](Self::render_vaapi) (docs/14 §6: Tier 1 and Tier 2
    /// differ only in where the bytes came from). The resulting `VkImage`
    /// rides in the [`OutputFrame`] exactly like a VAAPI render.
    ///
    /// Without the render stack (stub builds, or no `engine_init_renderer`
    /// yet — including every headless harness), the Tier-3 branch below gets
    /// the first chance when the `cpu-present` fallback is built and a
    /// presenter is attached; otherwise the frame passes through
    /// with a CPU-side payload: `native_handle` is NOT a GPU texture until
    /// the upload lands (Step 3 of docs/05-next-steps.md). This keeps the
    /// queue/acquire/release plumbing testable headlessly. A `to_cpu_frame`
    /// failure (non-NV12/P010 software format, no live AVFrame) also falls
    /// back to passthrough — `tracing::debug`, never a second warning.
    ///
    /// On a D3D11 context (Windows + `d3d11`, device attached) the Tier-2
    /// D3D11 arm at the top of the body runs first: `to_cpu_frame` (retrying
    /// planar YUV420P via `cpu_frame_from_software`) →
    /// `D3dFrame::upload_cpu_frame` → `D3dFrame` (Bug-3 fix, docs/38 item
    /// 1). It mirrors the Tier-1 tail in
    /// [`render_d3d11va`](Self::render_d3d11va): the uploaded texture rides
    /// in the [`OutputFrame`] with `d3d_frame: Some`, so the converter `blt`
    /// and the embedder sample it identically to a native import. No
    /// device, no uploadable bytes, or a failed upload all fall closed
    /// into the existing passthrough below.
    fn render_software(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        // Tier-2 SW decode → D3D11 upload arm (Bug-3 fix, docs/38 item 1).
        //
        // Shape: `to_cpu_frame` materialises the owned NV12/P010 bytes out
        // of the live `AVFrame` — or, when it rejects planar YUV420P
        // (MPEG-4 SW decode), the `cpu_frame_from_software` retry repacks
        // those bytes to NV12 first — `D3dFrame::upload_cpu_frame` re-uploads
        // them with `UpdateSubresource` into a single-slice texture at
        // container dims, and the frame flows through the SAME `OutputFrame`
        // / `D3dFrame` / present tail as a native import (single
        // construction below — no second present tail), exactly like the
        // Tier-1 staging tail in `render_d3d11va` (docs/14 §6: Tier 1 and
        // Tier 2 differ only in where the bytes came from; mpv
        // `video/out/vo_gpu_next.c:979-1113` `map_frame` falls through to
        // the plain software-upload path with the same frame construction
        // when there is no hwdec mapper).
        //
        // Warning discipline (docs/14 §10.5): the engagement stays silent
        // (`tracing::debug` only, never a bus warning); failures propagate
        // nowhere new — they fall closed into the passthrough below, and
        // the existing warned-once paths (`warned_software` here, the
        // render-loop path for the downstream present refusal) cover
        // observability. No new warning state.
        //
        // cfg rationale: `to_cpu_frame` lives behind
        // `engine-decode/ffmpeg`, which in this crate is enabled through
        // `linux-vaapi-vulkan` / `linux-nvdec-vulkan` or, on the Windows
        // box that owns a FFmpeg sysroot, `d3d11-sw-upload` (same proxy
        // as `materialize_tier3_cpu` below). The `d3d11` feature
        // deliberately does NOT imply it (see `[features]` in
        // `ffi/Cargo.toml`: coupling it would force a Windows FFmpeg
        // sysroot onto the sysroot-free msvc cross-check). Every new line
        // below compiles out off this triple, so Linux/stub/msvc-alone
        // builds behave byte-identically to before.
        #[cfg(all(
            target_os = "windows",
            feature = "d3d11",
            any(
                feature = "linux-vaapi-vulkan",
                feature = "linux-nvdec-vulkan",
                feature = "d3d11-sw-upload"
            )
        ))]
        if let Some(device) = self.d3d11_device.as_ref() {
            // MPEG-4 gap (docs/38 item 1): software decode vends planar
            // YUV420P, which `to_cpu_frame` rejects (NV12/P010 gate) — retry
            // through the YUV420P→NV12 repack before falling to passthrough.
            // NV12/P010 frames take the first arm exactly as before (the
            // retry never runs for them); anything the repack also rejects
            // keeps the same debug + passthrough spelling below.
            let cpu = match frame.to_cpu_frame() {
                Ok(cpu) => Ok(cpu),
                Err(_) => frame.cpu_frame_from_software(),
            };
            match cpu {
                Ok(cpu) => match D3dFrame::upload_cpu_frame(device, &cpu) {
                    Ok(d3d_frame) => {
                        return Ok(OutputFrame {
                            native_handle: d3d_frame.resource_ptr,
                            width: d3d_frame.width,
                            height: d3d_frame.height,
                            pts_seconds: frame.pts_seconds(),
                            color: frame.color_metadata.clone(),
                            crop: frame.crop,
                            orientation: frame.orientation,
                            sar: frame.sar,
                            d3d_frame: Some(d3d_frame),
                            // No closure needed: the `d3d_frame` field drops
                            // (COM release, thread-safe) with the
                            // `OutputFrame` wherever that happens — same as
                            // the Tier-1 tail in `render_d3d11va`.
                            recycle_drop: None,
                        });
                    }
                    Err(e) => {
                        tracing::debug!(
                            error = %e,
                            "software d3d11 upload failed; falling back to CPU passthrough"
                        );
                    }
                },
                Err(e) => {
                    tracing::debug!(
                        error = %e,
                        "software to_cpu_frame failed; falling back to CPU passthrough"
                    );
                }
            }
        }

        #[cfg(all(feature = "linux-vaapi-vulkan", feature = "libplacebo"))]
        if let Some(pipeline) = self.pipeline.as_mut() {
            match frame.to_cpu_frame() {
                Ok(cpu) => {
                    let params = engine_render::RenderParams {
                        output_width: frame.width,
                        output_height: frame.height,
                        color: frame.color_metadata.clone(),
                        hdr_tonemapping: false,
                        deband: true,
                        scale_filter: String::new(),
                    };
                    let out = pipeline
                        .pipeline
                        .render_software_upload(&cpu, &params)
                        .map_err(|e| EngineError::GpuError {
                            backend: "render".into(),
                            msg: e.to_string(),
                        })?;
                    return Ok(OutputFrame {
                        native_handle: out.vk_image as *mut c_void,
                        width: out.width,
                        height: out.height,
                        pts_seconds: frame.pts_seconds(),
                        color: frame.color_metadata.clone(),
                        crop: frame.crop,
                        orientation: frame.orientation,
                        sar: frame.sar,
                        d3d_frame: None,
                        recycle_drop: Some(Box::new(move || drop(out))),
                    });
                }
                Err(e) => {
                    tracing::debug!(
                        error = %e,
                        "software to_cpu_frame failed; falling back to CPU passthrough"
                    );
                }
            }
        }

        // Tier-3 CPU-present sink (docs/29 §2a): the frame cannot take a GPU
        // path (no pipeline took it above — including every headless
        // harness). When the `cpu-present` fallback is built AND a presenter
        // is attached, the already-materialised Tier-3 `CpuFrame` goes to the
        // present-side `present_nv12` / `present_p010` entries instead of
        // libplacebo. Exactly ONE transition warning per session through the
        // existing warned-once path (docs/14 §10.5) — per-frame presents stay
        // silent. Any failure falls through to the legacy passthrough below:
        // fail-clean, never a dropped frame. Default builds compile this
        // block out and behave exactly as before.
        #[cfg(feature = "cpu-present")]
        if probe_present_tier(self.gpu_pipeline_attached(), self.cpu_presenter.is_some())
            == PresentTier::CpuPresent
        {
            if !self.warned_software {
                self.warned_software = true;
                tracing::warn!(
                    "no GPU path available, using CPU present (Tier-3 softbuffer fallback)"
                );
            }
            if let Err(e) = self.present_tier3(&frame) {
                tracing::debug!(
                    error = %e,
                    "Tier-3 CPU present failed; falling back to CPU passthrough"
                );
            }
        }

        if !self.warned_software {
            self.warned_software = true;
            tracing::warn!(
                w = frame.width,
                h = frame.height,
                "software frame CPU passthrough (no render pipeline — call engine_init_renderer for GPU upload)"
            );
        }

        let payload = Arc::new(SoftFramePayload {
            width: frame.width,
            height: frame.height,
            pts_seconds: frame.pts_seconds(),
        });
        let keep_alive = Arc::clone(&payload);

        Ok(OutputFrame {
            native_handle: Arc::as_ptr(&payload) as *mut c_void,
            width: frame.width,
            height: frame.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: None,
            recycle_drop: Some(Box::new(move || {
                drop(keep_alive);
            })),
        })
    }
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

/// CPU-side payload backing a software-passthrough `OutputFrame`.
struct SoftFramePayload {
    width: u32,
    height: u32,
    pts_seconds: f64,
}

// ── Decode thread ───────────────────────────────────────────────────────────

/// The decode loop. Lives for the whole session: it survives EOF so a later
/// seek can restart decoding from the new position.
///
/// Audio rides this same thread (docs/04 S10 — no audio thread): every
/// iteration services the [`AudioPump`] (gate mirror + bounded audio drain)
/// before decoding its one video frame.
struct DecodeThread {
    source: Box<dyn DecodeSource + Send>,
    audio_source: Option<Box<dyn AudioDecodeSource + Send>>,
    audio_pump: Option<AudioPump>,
    frame_tx: Sender<FrameMsg>,
    ctrl_rx: Receiver<PlaybackCommand>,
    state_rx: Receiver<()>,
    shared: Arc<Shared>,
    eof_reported: bool,
    audio_eof_reported: bool,
}

impl DecodeThread {
    fn run(mut self) {
        loop {
            if self.shared.shutdown.load(Ordering::Acquire) {
                return;
            }

            // ── Audio: same thread, every pass (docs/04 S10). The gate
            // mirror inside runs even while paused so pause/start reaches
            // the backend promptly; the frame drain no-ops unless playing.
            self.service_audio();

            // ── Gate: block while paused, waking on play/pause or commands ──
            if !self.shared.playing.load(Ordering::Acquire) {
                crossbeam_channel::select! {
                    recv(&self.ctrl_rx) -> cmd => {
                        if let Ok(cmd) = cmd {
                            if self.on_command(cmd) {
                                return;
                            }
                        } else {
                            return; // caller dropped the channel
                        }
                    }
                    recv(&self.state_rx) -> _ => {} // re-check `playing`
                }
                continue;
            }

            // ── EOF: stay alive, waiting for a seek or shutdown ─────────────
            if self.eof_reported {
                if self.wait_for_seek_or_shutdown() {
                    return;
                }
                continue;
            }

            match self.source.next_frame() {
                Ok(Some(frame)) => {
                    // Send with back-pressure; a ctrl message can interrupt the
                    // send (rare) — the decoded frame is then simply dropped.
                    crossbeam_channel::select! {
                        send(&self.frame_tx, FrameMsg::Frame(frame)) -> r => {
                            if r.is_err() {
                                return; // render thread gone
                            }
                        }
                        recv(&self.ctrl_rx) -> cmd => {
                            if let Ok(cmd) = cmd {
                                if self.on_command(cmd) {
                                    return;
                                }
                            }
                        }
                    }
                }
                Ok(None) => {
                    self.eof_reported = true;
                    // Don't end playback from here: EOF must be reported only
                    // after the *render* thread has presented the last frame
                    // (mpv `STATUS_DRAINING` → `STATUS_EOF`, `player/video.c:1092-1121`).
                    // Push a FIFO marker behind the final frame; the blocking
                    // send orders it after every decoded frame and is unblocked
                    // by the render thread draining on shutdown.
                    if self.send_eof_marker() {
                        return;
                    }
                    tracing::info!("decode reached end of stream (EOF marker queued)");
                    if self.wait_for_seek_or_shutdown() {
                        return;
                    }
                }
                Err(e) => {
                    // A shutdown-issued interrupt is a clean stop, not a decode
                    // error (mpv treats AVERROR_EXIT the same way).
                    if matches!(e, DecodeError::Interrupted) {
                        tracing::debug!("decode interrupted by shutdown");
                        return;
                    }
                    self.shared
                        .event_bus
                        .push(EngineEvent::Error(e.to_string()));
                    *self.shared.state.lock() = PlaybackState::Error;
                    tracing::error!("decode error: {e}");
                    self.wait_for_shutdown();
                    return;
                }
            }
        }
    }

    /// Handle a command. Returns `true` when the thread should exit.
    fn on_command(&mut self, cmd: PlaybackCommand) -> bool {
        match cmd {
            PlaybackCommand::Shutdown => true,
            PlaybackCommand::Seek { target_us } => self.handle_seek_command(target_us),
        }
    }

    /// Service the audio pump from this (decode) thread: mirror the playing
    /// gate into the backend, then decode and feed a bounded run of audio
    /// frames ahead of the video frame, then refresh the sink delay.
    ///
    /// Video-first: an audio decode error warns and unwires the audio
    /// source — the session continues silent, never `Error`. `Interrupted`
    /// (shutdown) just returns; the main loop observes it on the video
    /// source next and exits cleanly.
    fn service_audio(&mut self) {
        let playing = self.shared.playing.load(Ordering::Acquire);
        let Some(pump) = self.audio_pump.as_mut() else {
            return;
        };
        pump.sync_playing(playing);
        if !playing || self.audio_eof_reported || self.audio_source.is_none() {
            pump.poll_delay();
            return;
        }
        for _ in 0..AUDIO_FRAMES_PER_TICK {
            let next = self.audio_source.as_mut().map(|s| s.next_audio_frame());
            match next {
                // Unreachable (pre-checked above): break rather than spin.
                None => break,
                Some(Ok(Some(frame))) => {
                    if let Some(pump) = self.audio_pump.as_mut() {
                        pump.feed(frame);
                    }
                }
                Some(Ok(None)) => {
                    self.audio_eof_reported = true;
                    break;
                }
                Some(Err(e)) => {
                    if matches!(e, DecodeError::Interrupted) {
                        return;
                    }
                    self.shared
                        .event_bus
                        .push(EngineEvent::Warning(format!("audio decode error: {e}")));
                    self.audio_source = None;
                    break;
                }
            }
        }
        if let Some(pump) = self.audio_pump.as_mut() {
            pump.poll_delay();
        }
    }

    /// Queue an `EndOfStream` marker behind the final decoded frame. Returns
    /// `true` when the thread should exit (render thread gone). The blocking
    /// send both enforces FIFO ordering (EOF cannot be reported before every
    /// frame was presented) and is provably unblocked by shutdown: the render
    /// thread drains its channel on exit (`RenderThread::run`).
    fn send_eof_marker(&mut self) -> bool {
        if self.frame_tx.send(FrameMsg::EndOfStream).is_err() {
            return true;
        }
        false
    }

    /// Handle a `Seek` command. Multiple seeks queued while one is in flight
    /// are coalesced into the last target: drain the ctrl channel, keep only
    /// the newest `target_us`, and perform a single decoder seek. This mirrors
    /// mpv's `queue_seek` (`playloop.c:454`), which overwrites `mpctx->seek`
    /// rather than enqueueing, so a trailing seek always wins.
    fn handle_seek_command(&mut self, first_target_us: i64) -> bool {
        let mut target_us = first_target_us;
        loop {
            match self.ctrl_rx.try_recv() {
                Ok(PlaybackCommand::Shutdown) => return true,
                Ok(PlaybackCommand::Seek { target_us: t }) => target_us = t,
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => return true,
            }
        }
        self.do_seek(target_us);
        false
    }

    /// Execute a decoder seek: reposition the source, flush its internals, and
    /// mark the stream for the render thread (via a `SeekFlush` marker pushed
    /// ahead of any post-seek frames) so it can discard pre-seek output.
    fn do_seek(&mut self, target_us: i64) {
        match self.source.seek(target_us) {
            Ok(()) => {
                self.eof_reported = false;
                // Audio follows the same seek (mpv `mp_seek` →
                // `clear_audio_output_buffers` + `reset_playback_state`,
                // `player/playloop.c:418-422`): the audio decoder repositions
                // best-effort — a failure warns, never fails the seek — and
                // the pump drops pre-seek buffers so post-seek audio starts
                // clean. Un-EOFs the audio side with the video side.
                if let Some(src) = self.audio_source.as_mut() {
                    if let Err(e) = src.seek(target_us) {
                        self.shared
                            .event_bus
                            .push(EngineEvent::Warning(format!("audio seek failed: {e}")));
                    }
                }
                if let Some(pump) = self.audio_pump.as_mut() {
                    pump.on_seek();
                }
                self.audio_eof_reported = false;
                // FIFO: the flush marker must precede every post-seek frame, so
                // the render thread discards pre-seek output in order. A blocking
                // send cannot be dropped when the frame channel is momentarily
                // full — exactly like mpv's `mp_seek`, which flushes the filter
                // chain (`reset_playback_state` → `mp_filter_reset`) before any
                // post-seek frame can flow.
                if self.frame_tx.send(FrameMsg::SeekFlush).is_err() {
                    return; // render thread gone
                }
                tracing::info!(target_us, "decoder seeked");
            }
            Err(e) => {
                // No flush marker will follow: release the render thread's
                // pacing gate so the next frame is paced normally again.
                self.shared.seek_in_flight.store(false, Ordering::Release);
                self.shared
                    .event_bus
                    .push(EngineEvent::Warning(format!("seek failed: {e}")));
            }
        }
    }

    /// Block until a seek or shutdown arrives (used after EOF).
    ///
    /// Returns `true` when the thread should exit (shutdown, or the caller
    /// dropped the channel). Returns `false` after a successful seek, which
    /// lets the main loop resume decoding from the new position.
    ///
    /// Parked at video EOF the loop still services audio on a short timeout
    /// so the audio tail drains to its own EOF instead of stalling behind a
    /// finished video stream (video-first: the video side is done, the sink
    /// still has audio to play).
    fn wait_for_seek_or_shutdown(&mut self) -> bool {
        loop {
            match self.ctrl_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(PlaybackCommand::Shutdown) => return true,
                Ok(PlaybackCommand::Seek { target_us }) => {
                    self.do_seek(target_us);
                    return false;
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    self.service_audio();
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return true,
            }
        }
    }

    /// Block until shutdown (used after a fatal decode error).
    fn wait_for_shutdown(&mut self) {
        loop {
            match self.ctrl_rx.recv() {
                Ok(PlaybackCommand::Shutdown) | Err(_) => return,
                Ok(PlaybackCommand::Seek { .. }) => {} // ignore in Error state
            }
        }
    }
}

// ── Render thread ───────────────────────────────────────────────────────────

/// The render loop. Owns the [`Renderer`] (and thus the libplacebo pipeline),
/// the output queue, and the recycle channel, so all GPU resource teardown runs
/// on this thread.
struct RenderThread {
    frame_rx: Receiver<FrameMsg>,
    recycle_rx: Receiver<OutputFrame>,
    shutdown_rx: Receiver<()>,
    state_rx: Receiver<()>,
    output: Arc<OutputQueue>,
    shared: Arc<Shared>,
    renderer: Renderer,
    /// Set after a `SeekFlush`; the first frame after it triggers `SeekComplete`.
    awaiting_seek: bool,
    /// Set after a `SeekFlush` (and on spawn): the first frame of a new segment
    /// re-anchors the clock to its own PTS so playback starts immediately rather
    /// than stalling on the segment's initial PTS (mirrors mpv starting the
    /// video clock at the first frame's PTS).
    anchor_pending: bool,
    /// Warn about render failures at most once.
    warned_error: bool,
    /// Total frames recycled back to this thread (observable for tests/debug).
    recycled: Arc<AtomicUsize>,
    /// Total frames pushed to the output queue. With `recycled` above, the
    /// pushed-minus-recycled gap bounds live decoder surfaces: unbounded
    /// growth means a retention leak, steady pressure means pool sizing.
    /// Logged periodically below (D3D11VA fixed-pool exhaustion watch).
    pushed: u64,
    /// Master clock used to pace presentation (see [`Shared::clock`]).
    clock: Arc<MediaClock>,
}

impl RenderThread {
    fn run(mut self) {
        loop {
            if self.shared.shutdown.load(Ordering::Acquire) {
                break;
            }

            // ── Paused: only recycle returned frames; drop stale ones ──────
            if !self.shared.playing.load(Ordering::Acquire) {
                crossbeam_channel::select! {
                    recv(&self.state_rx) -> _ => {} // re-check `playing`
                    recv(&self.shutdown_rx) -> _ => break,
                    recv(&self.recycle_rx) -> frame => {
                        if let Ok(frame) = frame {
                            self.recycle(frame);
                        }
                    }
                    recv(&self.frame_rx) -> msg => {
                        // Seek is legal while paused (scrubbing). Don't render
                        // frames while paused, but process the flush marker so
                        // the seek is armed and completes when playback resumes,
                        // and the EOF marker so an EOF reached while paused is
                        // still surfaced (frames are dropped, so "presented"
                        // degenerates to "drained" — see `handle_eof_marker`).
                        if let Ok(msg) = msg {
                            match msg {
                                FrameMsg::SeekFlush => self.handle_seek_flush(),
                                FrameMsg::EndOfStream => self.handle_eof_marker(),
                                FrameMsg::Frame(_) => {}
                            }
                            // State transitions happen while paused too (EOF →
                            // Ended, a seek that completes on resume is handled
                            // in the playing branch): flush observers.
                            self.flush_properties();
                        }
                    }
                }
                continue;
            }

            // Deterministic recycle drain (pool-exhaustion watch): released
            // frames must not wait behind pace sleeps or an always-ready
            // frame channel — select! only promises fairness among READY
            // branches, and a sleep services none. Drain the whole backlog
            // into teardown first, so release promptly frees pool surfaces.
            while let Ok(frame) = self.recycle_rx.try_recv() {
                self.recycle(frame);
            }

            crossbeam_channel::select! {
                recv(&self.frame_rx) -> msg => {
                    match msg {
                        Ok(msg) => self.on_frame_msg(msg),
                        Err(_) => break, // decode thread gone
                    }
                }
                recv(&self.recycle_rx) -> frame => {
                    if let Ok(frame) = frame {
                        self.recycle(frame);
                    }
                }
                recv(&self.shutdown_rx) -> _ => break,
                recv(&self.state_rx) -> _ => {} // re-check `playing` (pause)
            }
        }

        // Drain everything so the decode thread's senders unblock and every
        // outstanding GPU resource is freed on this thread.
        while let Ok(_msg) = self.frame_rx.try_recv() {}
        while let Ok(frame) = self.recycle_rx.try_recv() {
            self.recycle(frame);
        }
        self.output.clear_and_drop();
    }

    fn on_frame_msg(&mut self, msg: FrameMsg) {
        match msg {
            FrameMsg::SeekFlush => self.handle_seek_flush(),
            FrameMsg::EndOfStream => self.handle_eof_marker(),
            FrameMsg::Frame(frame) => {
                if self.awaiting_seek {
                    self.awaiting_seek = false;
                    let target_us = self.shared.seek_target_us.load(Ordering::Acquire);
                    let position = Duration::from_micros(target_us.max(0) as u64);
                    let resumed = self.shared.playing.load(Ordering::Acquire);
                    *self.shared.state.lock() = if resumed {
                        PlaybackState::Playing
                    } else {
                        PlaybackState::Paused
                    };
                    // S8: playback reinitialized by the seek (mpv
                    // `MPV_EVENT_PLAYBACK_RESTART`) — ahead of the completion
                    // so clients can detect the restart without polling.
                    self.shared.event_bus.push(EngineEvent::PlaybackRestart);
                    self.shared
                        .event_bus
                        .push(EngineEvent::SeekComplete { position });
                    tracing::info!(?position, "seek complete");
                }

                // Pace presentation to the clock before doing any work, so a
                // decode thread racing ahead can never flood the output queue
                // with frames whose time has not come (mpv: the VO thread
                // sleeps until frame->pts + duration — `vo.c` `vo_queue_frame`/
                // `wait_until` — rather than rendering eagerly).
                self.pace_frame(frame.pts_us);

                match self.renderer.render_frame(frame) {
                    Ok(out) => {
                        self.output.push(out);
                        self.pushed += 1;
                        // Pool-pressure telemetry (D3D11VA fixed-pool
                        // exhaustion watch): pushed-minus-recycled bounds the
                        // live surface census. Interval 12 (not 120): pool
                        // deaths land ~frame 80, and a coarser interval would
                        // never fire before one. Debug-level so hot paths
                        // stay quiet; the Windows box reports these lines
                        // around any future pool failure.
                        if self.pushed % 12 == 0 {
                            tracing::debug!(
                                pushed = self.pushed,
                                recycled = self.recycled.load(Ordering::Acquire),
                                frame_channel_len = self.frame_rx.len(),
                                output_len = self.output.len(),
                                recycle_backlog = self.recycle_rx.len(),
                                "pipeline depths"
                            );
                        }
                    }
                    Err(e) => {
                        if !self.warned_error {
                            self.warned_error = true;
                            self.shared
                                .event_bus
                                .push(EngineEvent::Warning(e.to_string()));
                        }
                        tracing::warn!("render skipped a frame: {e}");
                    }
                }
            }
        }
        // Frame tick (or EOF/seek completion): flush changed observed properties
        // so position/state observers track playback. mpv does the same on every
        // playloop iteration (`mp_client_send_property_changes`).
        self.flush_properties();
    }

    /// Flush changed observed properties onto the event bus (mpv
    /// `mp_client_send_property_changes`, `client.c:1755`).
    ///
    /// No-op when nothing is observed. When it runs, it emits at most one
    /// event per observer per value change (the registry tracks last values).
    fn flush_properties(&self) {
        if self.shared.properties.lock().is_empty() {
            return;
        }
        let state = *self.shared.state.lock();
        let params = self.shared.params.lock().clone();
        // No playlist queue and no media view on the render thread: the
        // queue is control-plane-only state and media snapshots refill only
        // at the FFI layer, so playlist/list observers are left untouched
        // (no emit, no `last` update) rather than fabricating values.
        let changes = self.shared.properties.lock().pump(
            &self.clock,
            &state,
            self.shared.duration_us,
            &params,
            None,
            None,
        );
        for change in changes {
            self.shared.event_bus.push(EngineEvent::PropertyChanged {
                id: change.id,
                kind: change.kind,
                value: change.value,
            });
        }
    }

    /// Wait until the clock reaches `pts_us` before presenting the frame.
    ///
    /// No-ops when the clock has never been started (e.g. tests, which drive
    /// the session without `engine_play`) and when playback is paused or shut
    /// down. The first frame of a new segment (spawn or post-seek) re-anchors
    /// the clock to its own PTS so the segment starts immediately instead of
    /// waiting out its initial PTS.
    fn pace_frame(&mut self, pts_us: i64) {
        loop {
            if !self.shared.playing.load(Ordering::Acquire)
                || self.shared.shutdown.load(Ordering::Acquire)
            {
                return;
            }
            if self.shared.seek_in_flight.load(Ordering::Acquire) {
                // A seek is in flight but its flush marker hasn't been reached
                // yet. The clock is frozen at the seek target, so any pre-seek
                // frame whose PTS lies beyond it would be paced forever (the
                // clock never advances to it) — skip pacing entirely and let
                // the loop drain toward the `SeekFlush` marker, which discards
                // this frame and re-arms the clock to the first post-seek
                // frame's PTS.
                return;
            }
            let now = self.clock.now_us();
            if now < 0 {
                // Clock not started (no `engine_play` yet) → no pacing.
                return;
            }
            if self.anchor_pending {
                self.anchor_pending = false;
                // A seek froze the clock at its target (`engine_seek`); re-anchor
                // to the first post-seek frame's PTS and unpause so playback
                // advances from here. mpv sets `playback_pts = video_pts` when
                // the first frame of a segment is displayed (`playloop.c:1135`)
                // and only then does `get_playback_time` start advancing past
                // `last_seek_pts`. `resume` is a no-op when the clock is running.
                self.clock.seek(Duration::from_micros(pts_us.max(0) as u64));
                self.clock.resume();
                continue;
            }
            if now >= pts_us {
                return;
            }
            // Slice the sleep so pause/shutdown stays responsive.
            std::thread::sleep(Duration::from_micros(((pts_us - now) as u64).min(10_000)));
        }
    }

    /// A seek has been issued: discard every pre-seek frame still in flight (the
    /// frame channel) and every pre-seek frame already rendered (the output
    /// queue), then arm the `SeekComplete` latch.
    ///
    /// Mirrors mpv's `mp_seek` → `reset_playback_state`: `mp_filter_reset`
    /// flushes the filter chain and `reset_video_state` (`video.c:107-110`)
    /// unrefs `next_frames[]` / `saved_frame`, discarding pre-seek output before
    /// the first post-seek frame can be displayed. All drops run here on the
    /// render thread, so GPU teardown happens on the owning thread.
    fn handle_seek_flush(&mut self) {
        // The channel behind the flush marker holds post-seek messages only
        // (single producer, FIFO: everything ahead of the marker is already
        // consumed). Drop early post-seek frames here — later ones still
        // complete the seek — but never swallow markers: a newer `SeekFlush`
        // just re-arms below, while an `EndOfStream` ends the new segment
        // (a seek to/past EOF yields no post-seek frame, so swallowing it
        // would park the state machine in `Seeking` with the decode thread
        // parked post-EOF and nothing left to complete the seek).
        let mut saw_eos = false;
        while let Ok(msg) = self.frame_rx.try_recv() {
            if matches!(msg, FrameMsg::EndOfStream) {
                self.handle_eof_marker();
                saw_eos = true;
            }
        }
        self.output.clear_and_drop();
        // The seek's flush marker has been processed: pre-seek frames can no
        // longer be confused with post-seek ones, so pacing may resume (the
        // first post-seek frame re-anchors the clock to its own PTS below).
        self.shared.seek_in_flight.store(false, Ordering::Release);
        // An EOS in the drain ended the segment instead of starting one: the
        // seek never completes, so leave `awaiting_seek` cleared (the next
        // seek re-arms it).
        self.awaiting_seek = !saw_eos;
        // The first post-seek frame re-anchors the clock to its own PTS so the
        // new segment starts immediately (the clock was already re-based to the
        // seek target by `engine_seek`; this covers segments whose keyframe is
        // ahead of the target).
        self.anchor_pending = true;
    }

    /// All frames have been presented (FIFO `EndOfStream` marker): end playback.
    ///
    /// Mirrors mpv's EOF path: the video driver only signals EOF once the final
    /// frame has been drained (`STATUS_DRAINING` → `STATUS_EOF`,
    /// `player/video.c:1092-1121`), and the last frame's duration is counted out
    /// before playback ends (`player/video.c:1098-1100`). Pacing already waited out
    /// that final frame in `pace_frame`, so this is the point where `Ended` /
    /// `EndOfFile` may be surfaced. `Ended` keeps `can_seek`/`can_play` true so
    /// a seek after EOF resumes decoding (the decode thread is parked in
    /// `wait_for_seek_or_shutdown`).
    fn handle_eof_marker(&mut self) {
        // The segment ended: no post-seek frame will complete an armed seek.
        self.awaiting_seek = false;
        *self.shared.state.lock() = PlaybackState::Ended;
        self.shared.event_bus.push(EngineEvent::EndOfFile);
        // Freeze the position at the end of the stream (mpv stops the video
        // clock at EOF; the reported position clamps to the file length —
        // `get_playback_time`, `playloop.c:573-586`).
        self.clock.pause();
        tracing::info!("end of stream: all frames presented");
    }

    /// Return a frame's GPU resources (runs its `recycle_drop` on this thread).
    fn recycle(&mut self, frame: OutputFrame) {
        if let Some(drop_fn) = frame.recycle_drop {
            drop_fn();
        }
        self.recycled.fetch_add(1, Ordering::Relaxed);
    }
}

// ── PlaybackSession ─────────────────────────────────────────────────────────

/// Owns one decode thread + one render thread plus their queues and channels.
///
/// Audio (when wired via [`PlaybackSession::attach_audio`]) rides the decode
/// thread — there is no third thread (docs/04 S10).
pub(crate) struct PlaybackSession {
    shared: Arc<Shared>,
    source: Option<Box<dyn DecodeSource + Send>>,
    audio_source: Option<Box<dyn AudioDecodeSource + Send>>,
    audio_pump: Option<AudioPump>,
    /// Shared written-frames counter, kept after the pump moves to the decode
    /// thread so the caller can observe audio progress headlessly.
    audio_progress: Option<Arc<AtomicU64>>,
    /// Cancellation flag shared with the decode source (installed as FFmpeg's
    /// `AVIOInterruptCB`). Set by [`PlaybackSession::shutdown`] so a decode
    /// thread blocked in demux I/O aborts promptly instead of hanging `join`.
    interrupt: Arc<AtomicBool>,
    frame_tx: Sender<FrameMsg>,
    frame_rx: Receiver<FrameMsg>,
    ctrl_tx: Sender<PlaybackCommand>,
    ctrl_rx: Receiver<PlaybackCommand>,
    shutdown_tx: Sender<()>,
    shutdown_rx: Receiver<()>,
    recycle_tx: Sender<OutputFrame>,
    recycle_rx: Receiver<OutputFrame>,
    output: Arc<OutputQueue>,
    /// One wake channel per worker thread (capacity 1 each), registered at
    /// spawn. `wake_threads` pings all of them on play/pause.
    state_txs: Mutex<Vec<Sender<()>>>,
    renderer: Option<Renderer>,
    threads: Vec<JoinHandle<()>>,
    pub(crate) video_streams: u32,
    pub(crate) audio_streams: u32,
    pub(crate) duration_us: Option<i64>,
    /// Number of frames returned to the render thread via the recycle channel
    /// (observable for tests/debugging).
    pub(crate) recycled: Arc<AtomicUsize>,
}

impl PlaybackSession {
    /// Build a session (no threads yet — spawned by [`PlaybackSession::spawn`]
    /// on the first `engine_play`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        source: Box<dyn DecodeSource + Send>,
        event_bus: Arc<EventBus>,
        state: Arc<Mutex<PlaybackState>>,
        properties: Arc<Mutex<PropertyRegistry>>,
        video_streams: u32,
        audio_streams: u32,
        duration_us: Option<i64>,
        interrupt: Arc<AtomicBool>,
        clock: Arc<MediaClock>,
        params: Arc<Mutex<PlaybackParams>>,
    ) -> Self {
        let (frame_tx, frame_rx) = bounded(FRAME_CHANNEL_DEPTH);
        let (ctrl_tx, ctrl_rx) = bounded(8);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let (recycle_tx, recycle_rx) = bounded(16);

        let shared = Arc::new(Shared {
            playing: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            state,
            event_bus,
            seek_target_us: AtomicI64::new(0),
            seek_in_flight: AtomicBool::new(false),
            clock,
            properties,
            duration_us,
            params,
        });

        Self {
            shared,
            source: Some(source),
            audio_source: None,
            audio_pump: None,
            audio_progress: None,
            interrupt,
            frame_tx,
            frame_rx,
            ctrl_tx,
            ctrl_rx,
            shutdown_tx,
            shutdown_rx,
            recycle_tx,
            recycle_rx,
            output: Arc::new(OutputQueue::new(OUTPUT_QUEUE_DEPTH)),
            state_txs: Mutex::new(Vec::new()),
            renderer: None,
            threads: Vec::new(),
            video_streams,
            audio_streams,
            duration_us,
            recycled: Arc::new(AtomicUsize::new(0)),
        }
    }

    // ── Accessors used by the C layer ─────────────────────────────────────

    pub(crate) fn set_playing(&self, value: bool) {
        self.shared.playing.store(value, Ordering::Release);
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    pub(crate) fn set_seek_target(&self, target_us: i64) {
        self.shared
            .seek_target_us
            .store(target_us, Ordering::Release);
    }

    /// Signal the render thread that a seek is in flight (`engine_seek`):
    /// pacing is suspended until the seek's `SeekFlush` marker is processed.
    pub(crate) fn begin_seek(&self) {
        self.shared.seek_in_flight.store(true, Ordering::Release);
    }

    /// Wake both worker threads so they re-check `playing` (used on play/pause).
    pub(crate) fn wake_threads(&self) {
        let txs = self.state_txs.lock();
        for tx in txs.iter() {
            let _ = tx.try_send(());
        }
    }

    pub(crate) fn send_seek(&self, target_us: i64) {
        let _ = self.ctrl_tx.send(PlaybackCommand::Seek { target_us });
    }

    pub(crate) fn pop_output(&self) -> Option<OutputFrame> {
        self.output.pop()
    }

    pub(crate) fn recycle_sender(&self) -> Sender<OutputFrame> {
        self.recycle_tx.clone()
    }

    pub(crate) fn output_len(&self) -> usize {
        self.output.len()
    }

    /// Attach the audio pump + source at session start (before [`spawn`](PlaybackSession::spawn)).
    ///
    /// Best-effort by construction: a session without audio simply has none
    /// and every audio touch on the decode thread no-ops. The C layer calls
    /// this once from `load_path` when the file carries an audio stream.
    pub(crate) fn attach_audio(
        &mut self,
        source: Box<dyn AudioDecodeSource + Send>,
        pump: AudioPump,
    ) {
        self.audio_progress = Some(pump.progress_handle());
        self.audio_source = Some(source);
        self.audio_pump = Some(pump);
    }

    /// Whether an audio pump is wired (an audio stream was found at load).
    pub(crate) fn has_audio(&self) -> bool {
        self.audio_pump.is_some()
    }

    /// Cumulative audio frames handed to the backend, if audio is wired.
    /// Reads the pump's shared counter, so it works after `spawn` moved the
    /// pump onto the decode thread.
    pub(crate) fn audio_frames_written(&self) -> Option<u64> {
        self.audio_progress
            .as_ref()
            .map(|p| p.load(Ordering::Relaxed))
    }

    // ── Lifecycle ─────────────────────────────────────────────────────────

    /// Attach the render pipeline created by `engine_init_renderer` so it is
    /// moved into the render thread (and dropped there) at spawn.
    #[cfg(feature = "libplacebo")]
    pub(crate) fn attach_pipeline(&mut self, pipeline: Option<Box<crate::RenderPipelineHandle>>) {
        match &mut self.renderer {
            Some(r) => r.attach_pipeline(pipeline),
            None => {
                let mut r = Renderer::new();
                r.attach_pipeline(pipeline);
                self.renderer = Some(r);
            }
        }
    }

    /// Attach the shared D3D11 device (cloned at spawn) so it moves into the
    /// render thread at spawn. Mirrors `attach_pipeline`.
    pub(crate) fn attach_d3d11_device(&mut self, device: Option<D3dDevice>) {
        match &mut self.renderer {
            Some(r) => r.attach_d3d11_device(device),
            None => {
                let mut r = Renderer::new();
                r.attach_d3d11_device(device);
                self.renderer = Some(r);
            }
        }
    }

    /// Attach the wrapped D3D12 device (cloned at spawn) so it moves into
    /// the render thread at spawn. Mirrors `attach_d3d11_device`.
    pub(crate) fn attach_d3d12_device(&mut self, device: Option<D3d12Device>) {
        match &mut self.renderer {
            Some(r) => r.attach_d3d12_device(device),
            None => {
                let mut r = Renderer::new();
                r.attach_d3d12_device(device);
                self.renderer = Some(r);
            }
        }
    }

    /// Attach the CPU presenter slot (cloned at spawn) so it moves into
    /// the render thread at spawn. Mirrors `attach_d3d12_device`. Ships
    /// empty (`None`) until the Mode-B window wiring lands with a live
    /// presenter — the forwarder alone changes no behavior. Gated like the
    /// `Renderer` method and the `CpuPresenter` type: without
    /// `cpu-present` neither exists.
    #[cfg(feature = "cpu-present")]
    pub(crate) fn attach_cpu_presenter(
        &mut self,
        presenter: Option<engine_present::CpuPresenter>,
    ) {
        match &mut self.renderer {
            Some(r) => r.attach_cpu_presenter(presenter),
            None => {
                let mut r = Renderer::new();
                r.attach_cpu_presenter(presenter);
                self.renderer = Some(r);
            }
        }
    }

    /// Spawn the worker threads. Idempotent (safe to call on resume).
    ///
    /// Must be called after `playing` is set so the threads start working.
    pub(crate) fn spawn(&mut self) {
        if !self.threads.is_empty() {
            return;
        }

        let source = self.source.take().expect("session already spawned");
        let renderer = self.renderer.take().unwrap_or_else(Renderer::new);

        let (decode_wake_tx, decode_wake_rx) = bounded(1);
        let (render_wake_tx, render_wake_rx) = bounded(1);
        self.state_txs
            .lock()
            .extend([decode_wake_tx, render_wake_tx]);

        let decode = DecodeThread {
            source,
            audio_source: self.audio_source.take(),
            audio_pump: self.audio_pump.take(),
            frame_tx: self.frame_tx.clone(),
            ctrl_rx: self.ctrl_rx.clone(),
            state_rx: decode_wake_rx,
            shared: Arc::clone(&self.shared),
            eof_reported: false,
            audio_eof_reported: false,
        };
        let render = RenderThread {
            frame_rx: self.frame_rx.clone(),
            recycle_rx: self.recycle_rx.clone(),
            shutdown_rx: self.shutdown_rx.clone(),
            state_rx: render_wake_rx,
            output: Arc::clone(&self.output),
            shared: Arc::clone(&self.shared),
            renderer,
            awaiting_seek: false,
            anchor_pending: true,
            warned_error: false,
            recycled: Arc::clone(&self.recycled),
            pushed: 0,
            clock: Arc::clone(&self.shared.clock),
        };

        self.threads.push(
            std::thread::Builder::new()
                .name("engine-decode".into())
                .spawn(move || decode.run())
                .expect("failed to spawn decode thread"),
        );
        self.threads.push(
            std::thread::Builder::new()
                .name("engine-render".into())
                .spawn(move || render.run())
                .expect("failed to spawn render thread"),
        );
    }

    /// Signal shutdown and join both threads. All GPU teardown happens on the
    /// render thread before this returns. Idempotent.
    pub(crate) fn shutdown(&mut self) {
        if self.threads.is_empty() {
            return;
        }
        // Signal the FFmpeg interrupt callback FIRST, so a decode thread
        // blocked in demux I/O (`av_read_frame`, `avformat_seek_file`) aborts
        // and can observe the ctrl Shutdown instead of hanging `join`.
        self.interrupt.store(true, Ordering::Release);
        self.shared.shutdown.store(true, Ordering::Release);
        let _ = self.ctrl_tx.send(PlaybackCommand::Shutdown);
        let _ = self.shutdown_tx.send(());
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
        tracing::info!("playback session shut down");
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::PropertyKind;
    use engine_decode::{ColorMetadata, HwSurfaceHandle};
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    /// Synthetic decoded frame with a unique PTS/frame number.
    fn synth_frame(frame_number: u64) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::Software {
                width: 64,
                height: 48,
                pix_fmt: 0,
            },
            (frame_number * 40_000) as i64,
            40_000,
            64,
            48,
            frame_number,
            ColorMetadata::default(),
        )
    }

    #[test]
    fn output_queue_evicts_oldest() {
        let drops = Arc::new(AtomicUsize::new(0));
        let q = OutputQueue::new(OUTPUT_QUEUE_DEPTH);

        for i in 0..5 {
            let drops = Arc::clone(&drops);
            let frame = OutputFrame {
                native_handle: i as *mut c_void,
                width: i as u32,
                height: 1,
                pts_seconds: i as f64,
                color: ColorMetadata::default(),
                crop: CropRect::default(),
                orientation: FrameOrientation::default(),
                sar: SampleAspectRatio::default(),
                d3d_frame: None,
                recycle_drop: Some(Box::new(move || {
                    drops.fetch_add(1, Ordering::Relaxed);
                })),
            };
            q.push(frame);
        }

        // Capacity OUTPUT_QUEUE_DEPTH → the two oldest (0, 1) were evicted
        // and their drop closures ran synchronously on push.
        assert_eq!(q.len(), 3);
        assert_eq!(drops.load(Ordering::Relaxed), 2);

        // Remaining are the three newest, in FIFO order.
        let first = q.pop().unwrap();
        assert_eq!(first.pts_seconds, 2.0);
        let second = q.pop().unwrap();
        assert_eq!(second.pts_seconds, 3.0);
        let third = q.pop().unwrap();
        assert_eq!(third.pts_seconds, 4.0);
        assert!(q.pop().is_none());
    }

    /// Without an attached pipeline `render_software` keeps the legacy CPU
    /// passthrough: queue/acquire/release stay testable headlessly. In
    /// full-feature builds the `to_cpu_frame` attempt on this synthetic
    /// frame fails (no live AVFrame guard) and falls back to the same
    /// passthrough — one contract on every config.
    #[test]
    fn render_software_passthrough_without_pipeline() {
        let mut renderer = Renderer::new();
        assert!(!renderer.warned_software);
        let out = renderer
            .render_software(synth_frame(3))
            .expect("passthrough must succeed");
        assert!(renderer.warned_software);
        assert!(!out.native_handle.is_null());
        assert_eq!((out.width, out.height), (64, 48));
        assert_eq!(out.pts_seconds, 3.0 * 40_000.0 / 1_000_000.0);
        assert!(out.d3d_frame.is_none());
        assert!(out.recycle_drop.is_some());
        // Second frame: warned-once stays silent but still passes through.
        let out2 = renderer
            .render_software(synth_frame(4))
            .expect("passthrough must succeed");
        assert_eq!(out2.pts_seconds, 4.0 * 40_000.0 / 1_000_000.0);
    }

    /// Dispatch-level pin for the Tier-2 D3D11 arm (docs/38 item 1): with no
    /// D3D11 device attached, a software frame routed through `render_frame`
    /// must fail closed into the legacy CPU passthrough — never an error,
    /// never a panic, never a `d3d_frame`. Runs on every config; on the
    /// arm builds (Windows + `d3d11` + FFmpeg proxy) it exercises the new
    /// `d3d11_device.is_some()` gate's `None` path, everywhere else it pins
    /// the byte-identical passthrough. Warned-once discipline is reused,
    /// not extended: exactly one `warned_software` transition for two
    /// frames.
    #[test]
    fn render_frame_software_without_d3d11_device_keeps_passthrough() {
        let mut renderer = Renderer::new();
        renderer.attach_d3d11_device(None);
        assert!(!renderer.warned_software);
        for n in 0..2 {
            let out = renderer
                .render_frame(synth_frame(n))
                .expect("no-device software frame must pass through");
            assert!(!out.native_handle.is_null());
            assert_eq!((out.width, out.height), (64, 48));
            assert!(out.d3d_frame.is_none());
            assert!(out.recycle_drop.is_some());
        }
        assert!(
            renderer.warned_software,
            "passthrough must reuse the single warned-once transition"
        );
    }

    /// Dispatch-level pin for the YUV420P retry (docs/38 item 1): a planar
    /// YUV420P software frame with no live bytes — the handle shape MPEG-4
    /// SW decode vends — routed through `render_software` with no D3D11
    /// device attached must keep the legacy CPU passthrough (warned-once,
    /// `d3d_frame: None`), never an error. The retry engagement itself
    /// (YUV420P → NV12 → upload) is pinned headlessly by the decode-side
    /// dispatch test (`yuv420p_retry_engages_where_to_cpu_frame_fails`,
    /// the exact `to_cpu_frame`-Err condition this arm retries on) and on
    /// hardware by the P1 `d3d11_player` run — the windows-only upload arm
    /// cannot execute on this box.
    #[test]
    fn render_software_yuv420p_without_device_keeps_passthrough() {
        let mut renderer = Renderer::new();
        renderer.attach_d3d11_device(None);
        assert!(!renderer.warned_software);
        // pix_fmt 0 == AV_PIX_FMT_YUV420P: the MPEG-4 handle shape.
        let frame = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 64,
                height: 48,
                pix_fmt: 0,
            },
            40_000,
            40_000,
            64,
            48,
            1,
            ColorMetadata::default(),
        );
        let out = renderer
            .render_software(frame)
            .expect("YUV420P without device must pass through");
        assert!(renderer.warned_software);
        assert!(!out.native_handle.is_null());
        assert_eq!((out.width, out.height), (64, 48));
        assert!(out.d3d_frame.is_none());
        assert!(out.recycle_drop.is_some());
    }

    /// Fail-clean spellings the Tier-2 D3D11 arm relies on when unbuilt
    /// (off the D3D stack there is no device to upload with and no live
    /// bytes to upload — every failure below must carry a diagnostic,
    /// never panic or succeed silently):
    /// * the stub `D3dFrame::upload_cpu_frame` reports `NotBuilt`, which
    ///   maps to `EngineError::GpuError { backend: "d3d" }` (same mapping
    ///   the Tier-1 tail in `render_d3d11va` uses);
    /// * an un-materialisable software frame reports `DecodeError`,
    ///   which maps to `EngineError::DecodeError` (the
    ///   `to_cpu_frame`-failure fallthrough spelling).
    ///
    /// Pure mapping assertions — no GPU, no FFmpeg, runs on every config
    /// where the upload primitive is a stub. Where the primitive is real
    /// (Windows + `d3d11`) this compiles out: the live upload path is
    /// box-proven via the P1 `d3d11_player` run (docs/38 item 1), never
    /// claimed from a stub build.
    #[cfg(not(all(target_os = "windows", feature = "d3d11")))]
    #[test]
    fn tier2_d3d11_unbuilt_errors_carry_diagnostics() {
        let unbuilt = EngineError::from(engine_gpu_d3d::GpuD3dError::NotBuilt);
        let msg = unbuilt.to_string();
        assert!(
            matches!(unbuilt, EngineError::GpuError { .. }),
            "NotBuilt must map to GpuError, got: {msg}"
        );
        assert!(
            msg.contains("d3d"),
            "GpuError must name the backend, got: {msg}"
        );
        let no_bytes = EngineError::from(engine_decode::DecodeError::SurfaceExtract(
            "Tier-2 D3D11 upload needs software frame bytes".into(),
        ));
        let msg = no_bytes.to_string();
        assert!(
            matches!(no_bytes, EngineError::DecodeError { .. }),
            "un-materialisable bytes must map to DecodeError, got: {msg}"
        );
        assert!(!msg.is_empty(), "diagnostic must not be empty");
    }

    /// Synthetic NVDEC frame (Linux-only handle). No live AVFrame guard, so
    /// the Tier-1 layout extraction would fail downstream — but the dispatch
    /// and pipeline gates run first, which is what these tests pin.
    #[cfg(target_os = "linux")]
    fn synth_nvdec_frame(frame_number: u64) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::Nvdec { cu_device_ptr: 0 },
            (frame_number * 40_000) as i64,
            40_000,
            64,
            48,
            frame_number,
            ColorMetadata::default(),
        )
    }

    /// Synthetic VAAPI frame (Linux-only handle). No DRM fd behind it, so
    /// every render path fails cleanly — the warning-discipline probe below.
    #[cfg(target_os = "linux")]
    fn synth_vaapi_frame(frame_number: u64) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::Vaapi {
                surface_id: 1,
                drm_device_fd: -1,
            },
            (frame_number * 40_000) as i64,
            40_000,
            64,
            48,
            frame_number,
            ColorMetadata::default(),
        )
    }

    /// With the full NVDEC stack but no attached pipeline, an NVDEC frame
    /// must fail with a clean `InvalidState` naming the fix — never a panic,
    /// never a silent success, never a driver touch (the pipeline gate runs
    /// before layout extraction, import, and readback).
    #[cfg(all(
        feature = "linux-nvdec-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    #[test]
    fn render_nvdec_needs_pipeline() {
        let mut renderer = Renderer::new();
        let err = match renderer.render_frame(synth_nvdec_frame(0)) {
            Ok(_) => panic!("NVDEC must not render without a pipeline"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("no render pipeline"),
            "error must name the fix, got: {msg}"
        );
    }

    /// With the full VAAPI stack but no attached pipeline, a VAAPI frame
    /// must fail with a clean `InvalidState` naming the fix — never a panic,
    /// never a silent success, never a driver touch (the pipeline gate runs
    /// before import and readback). Mirror of `render_nvdec_needs_pipeline`;
    /// pins the VAAPI Tier-0→Tier-1 tail entry gate.
    #[cfg(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    #[test]
    fn render_vaapi_needs_pipeline() {
        let mut renderer = Renderer::new();
        let err = match renderer.render_frame(synth_vaapi_frame(0)) {
            Ok(_) => panic!("VAAPI must not render without a pipeline"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("no render pipeline"),
            "error must name the fix, got: {msg}"
        );
    }

    /// Without the NVDEC stack an NVDEC frame must fail with a clean
    /// `EngineError` — never a panic, never a silent success. (With the
    /// stack the same frame takes the `render_nvdec` arm above.) Linux-only:
    /// the `Nvdec` handle variant itself is Linux-gated, like the Windows
    /// `d3d11va_frame_errors_cleanly_off_target` twin.
    #[cfg(all(
        target_os = "linux",
        not(all(feature = "linux-nvdec-vulkan", feature = "libplacebo"))
    ))]
    #[test]
    fn nvdec_frame_errors_cleanly_without_stack() {
        let mut renderer = Renderer::new();
        let err = match renderer.render_frame(synth_nvdec_frame(0)) {
            Ok(_) => panic!("NVDEC must not render without the Linux+nvdec stack"),
            Err(e) => e,
        };
        assert!(
            !err.to_string().is_empty(),
            "import failure must carry a diagnostic, got empty"
        );
    }

    /// Warning discipline (docs/14 §9, §10.5): per-frame render failures —
    /// including Tier-1-exhausted frames — surface through the single
    /// warned-once path, never as per-frame bus warnings. Drive five failing
    /// VAAPI frames (no pipeline on any Linux config: stub builds hit the
    /// unsupported-surface catch-all, full builds hit the no-pipeline gate)
    /// through a live session and assert exactly one `Warning` reaches the
    /// bus. The FIFO `EndOfStream` marker lands behind every frame, so the
    /// observed `EndOfFile` proves all five failures were processed first.
    #[cfg(target_os = "linux")]
    #[test]
    fn session_render_failures_warn_once() {
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let source = Box::new(TestSource {
            rx: src_rx,
            seek_count: Arc::new(AtomicUsize::new(0)),
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::new(MediaClock::new()),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();

        for i in 0..5 {
            src_tx.send(synth_vaapi_frame(i)).unwrap();
        }
        drop(src_tx);

        // Wait for EndOfFile: every failure is FIFO-ahead of it. Count
        // warnings from the start — the first loop must not discard them.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut saw_eof = false;
        let mut warnings = 0usize;
        while std::time::Instant::now() < deadline {
            if let Some(ev) = event_bus.try_recv() {
                match ev {
                    EngineEvent::EndOfFile => {
                        saw_eof = true;
                        break;
                    }
                    EngineEvent::Warning(msg) => {
                        warnings += 1;
                        assert!(!msg.is_empty(), "warning must carry a diagnostic");
                    }
                    _ => {}
                }
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(saw_eof, "EndOfFile must fire after the failing frames");

        // Drain everything else: no second warning may arrive late.
        std::thread::sleep(Duration::from_millis(100));
        while let Some(ev) = event_bus.try_recv() {
            if let EngineEvent::Warning(msg) = ev {
                warnings += 1;
                assert!(!msg.is_empty(), "warning must carry a diagnostic");
            }
        }
        assert_eq!(
            warnings, 1,
            "five per-frame failures must produce exactly one bus warning"
        );
        assert_eq!(
            session.output_len(),
            0,
            "failed frames must never reach the output queue"
        );

        session.shutdown();
    }

    /// Lavapipe loop core (§10.6), BOX-GATED: synthetic NV12 `CpuFrame` →
    /// `render_software_upload` (the exact shared tail the Tier-1 per-frame
    /// fallbacks call) → assert a live output handle with correct dims.
    ///
    /// Needs a Vulkan device — lavapipe ICD or real GPU. This VM has neither
    /// (no ICD), so this stays `#[ignore]`d here and runs on a lavapipe box
    /// with:
    /// `cargo test -p engine-ffi --features linux-vaapi-vulkan,libplacebo,linux-nvdec-vulkan tier1_upload_loop_lavapipe -- --ignored`.
    /// Do NOT claim it ran until it goes green there.
    #[cfg(all(
        feature = "linux-nvdec-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    #[test]
    #[ignore = "box-gated (§10.6): needs a Vulkan device (lavapipe ICD or real GPU)"]
    fn tier1_upload_loop_lavapipe() {
        use engine_decode::CpuFrame;
        use engine_gpu_vulkan::VulkanDevice;
        use engine_render::{RenderParams, RenderPipeline};

        let device = VulkanDevice::create(None).expect("lavapipe box must create a device");
        let pipeline =
            RenderPipeline::create(&device).expect("lavapipe box must create a pipeline");

        // 64×48 NV12, compact strides, mid-grey content.
        let cpu = CpuFrame::new(
            64,
            48,
            CpuFrame::PIX_FMT_NV12,
            [vec![0x80u8; 64 * 48], vec![0x80u8; 64 * 24]],
            [64, 64],
            ColorMetadata::default(),
            0,
        )
        .expect("synthetic CpuFrame must validate");
        let params = RenderParams {
            output_width: 64,
            output_height: 48,
            color: ColorMetadata::default(),
            hdr_tonemapping: false,
            deband: true,
            scale_filter: String::new(),
        };
        let out = pipeline
            .render_software_upload(&cpu, &params)
            .expect("lavapipe upload must succeed");
        assert_ne!(out.vk_image, 0, "upload must yield a live VkImage");
        assert_eq!((out.width, out.height), (64, 48));
    }

    /// The frame-channel bound feeds the D3D11VA pool formula: changing one
    /// without the other starves or wastes decoder surfaces (docs/24 §2.4).
    /// The formula itself is pinned in `engine-decode`; this test pins the
    /// tie between the two crates.
    #[test]
    fn pool_inputs_match_channel_bounds() {
        use engine_decode::decoder::{
            d3d11_pool_size, D3D11_MAX_EMBEDDER_HELD, D3D11_OUTPUT_QUEUE_DEPTH, D3D11_RENDER_HELD,
            D3D11_RENDER_QUEUE_DEPTH, D3D11_TRANSIENT_HEADROOM,
        };
        assert_eq!(
            FRAME_CHANNEL_DEPTH, D3D11_OUTPUT_QUEUE_DEPTH as usize,
            "pool channel term tracks the frame channel"
        );
        assert_eq!(
            OUTPUT_QUEUE_DEPTH, D3D11_RENDER_QUEUE_DEPTH as usize,
            "pool output term tracks the output queue"
        );
        // Non-floor case: pool = codec + channel + render + output + held
        // + transient.
        assert_eq!(
            d3d11_pool_size(
                10,
                FRAME_CHANNEL_DEPTH as u32,
                OUTPUT_QUEUE_DEPTH as u32,
                D3D11_MAX_EMBEDDER_HELD
            ),
            10 + FRAME_CHANNEL_DEPTH as u32
                + engine_decode::decoder::D3D11_RENDER_HELD
                + OUTPUT_QUEUE_DEPTH as u32
                + D3D11_MAX_EMBEDDER_HELD
                + D3D11_TRANSIENT_HEADROOM
        );
    }

    /// A D3D11VA frame on a Windows build without the `d3d11` feature must
    /// fail with a clean `EngineError` — never a panic, never a silent
    /// success. (With the feature the same arm imports zero-copy; without a
    /// device to import with there is only the clean error.) Windows-only:
    /// the `D3d11va` handle variant itself is Windows-gated, so Linux has
    /// no such frame to feed this arm.
    #[cfg(target_os = "windows")]
    #[test]
    fn d3d11va_frame_errors_cleanly_off_target() {
        let frame = HwFrame::new(
            HwSurfaceHandle::D3d11va {
                texture_ptr: std::ptr::null_mut(),
                subresource: 0,
            },
            0,
            40_000,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let mut renderer = Renderer::new();
        // `err().expect(...)`, not `expect_err(...)`: the latter needs
        // `OutputFrame: Debug` (it prints the unexpected `Ok` value) and
        // `OutputFrame` holds a `Box<dyn FnOnce()>` that can never be
        // `Debug`. Same contract — panics with this message on success.
        let err = renderer
            .render_frame(frame)
            .err()
            .expect("D3D11VA must not render without the Windows+d3d11 stack");
        assert!(
            !err.to_string().is_empty(),
            "import failure must carry a diagnostic, got empty"
        );
    }

    /// A VideoToolbox frame on macOS without an attached Metal device must
    /// fail with a clean `EngineError` naming the fix — never a panic, never
    /// a silent success, never a driver touch (the device gate runs before
    /// import and readback). (With the device + import row the same arm
    /// imports zero-copy; without a device to import with there is only the
    /// clean error.) macOS-only: the `VideoToolbox` handle variant itself is
    /// macOS-gated, so Linux has no such frame to feed this arm.
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only test; the Linux VM compiles it
    /// out (same pattern as `d3d11va_frame_errors_cleanly_off_target` on
    /// Windows). macOS CI must run it.
    #[cfg(target_os = "macos")]
    #[test]
    fn videotoolbox_frame_errors_cleanly_without_device() {
        let frame = HwFrame::new(
            HwSurfaceHandle::VideoToolbox {
                cv_pixel_buffer: std::ptr::null_mut(),
            },
            0,
            40_000,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let mut renderer = Renderer::new();
        let err = renderer
            .render_frame(frame)
            .expect_err("VideoToolbox must not render without a Metal device");
        let msg = err.to_string();
        assert!(
            msg.contains("no Metal device"),
            "error must name the fix, got: {msg}"
        );
    }

    /// Drive a full session end to end with synthetic software frames: decode
    /// source → render thread → output queue → pop (what `engine_acquire_frame`
    /// does) → recycle (what `engine_release_frame` does). Asserts the recycle
    /// happens on the render thread (the `recycled` counter only increments
    /// there).
    #[test]
    fn session_roundtrip_software_frames() {
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let source = Box::new(TestSource {
            rx: src_rx,
            seek_count: Arc::new(AtomicUsize::new(0)),
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::new(MediaClock::new()),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();

        // Feed three frames, then EOF.
        for i in 0..3 {
            src_tx.send(synth_frame(i)).unwrap();
        }
        drop(src_tx);

        // Wait for all three frames to appear on the output queue.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while session.output_len() < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            session.output_len(),
            3,
            "all frames should reach the output queue"
        );

        // "Acquire" each frame and check its metadata (mirrors engine_acquire_frame).
        let mut frames = Vec::new();
        for expected in 0..3 {
            let frame = session.pop_output().expect("frame available");
            assert_eq!(frame.width, 64);
            assert_eq!(frame.height, 48);
            assert_eq!(frame.pts_seconds, (expected as f64) * 0.04);
            assert!(!frame.native_handle.is_null());
            frames.push(frame);
        }
        assert!(session.pop_output().is_none(), "queue drained");

        // "Release" each frame the way `engine_release_frame` does: hand it
        // back over the recycle channel. The drop closure must then run on the
        // render thread — the `recycled` counter only increments there.
        assert_eq!(session.recycled.load(Ordering::Relaxed), 0);
        for frame in frames {
            session.recycle_sender().send(frame).unwrap();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while session.recycled.load(Ordering::Relaxed) < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            session.recycled.load(Ordering::Relaxed),
            3,
            "frames must be recycled back to the render thread"
        );

        // EOF is emitted by the *render* thread once the FIFO `EndOfStream`
        // marker arrives behind the final frame (mpv STATUS_DRAINING→STATUS_EOF).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let eof_event = loop {
            if let Some(ev) = event_bus.try_recv() {
                break ev;
            }
            if std::time::Instant::now() >= deadline {
                break EngineEvent::Shutdown;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(
            matches!(eof_event, EngineEvent::EndOfFile),
            "expected EndOfFile, got {eof_event:?}"
        );

        session.shutdown();
    }

    /// Drive a seek end to end: pre-seek frames land on the output queue, the
    /// seek clears them (mirroring mpv `reset_playback_state`), exactly one
    /// `SeekComplete` fires on the first post-seek frame, and the output queue
    /// afterwards holds only post-seek frames.
    ///
    /// Load-hardened like `session_coalesces_rapid_seeks` (same defect family:
    /// the old 5 s sleep-polled pump flaked under full-workspace parallel load
    /// — reproduced "expected exactly one SeekComplete event" under CPU
    /// pressure on the unmodified test). Rendezvous pump via
    /// [`RendezvousSource`] + [`spawn_pump`], failsafe-only 120 s bounds.
    #[test]
    fn session_seek_clears_output_and_emits_complete() {
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let seek_count = Arc::new(AtomicUsize::new(0));
        let (seek_tx, seek_rx) = bounded::<()>(1);
        let source = Box::new(RendezvousSource {
            rx: src_rx,
            seek_count: Arc::clone(&seek_count),
            seek_notify: seek_tx,
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::new(MediaClock::new()),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();

        // Three pre-seek frames (pts 0.00 / 0.04 / 0.08).
        for i in 0..3 {
            src_tx.send(synth_frame(i)).unwrap();
        }
        // Failsafe-only bound: these frames must flow with live threads; the
        // deadline absorbs scheduling delay, not logic.
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while session.output_len() < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.output_len(), 3, "pre-seek frames should be queued");
        let recycled_baseline = session.recycled.load(Ordering::Relaxed);

        // Issue the seek, then pump post-seek frames (pts 10.0 + n*0.04) until
        // the decode loop has picked up the ctrl command — rendezvous, not
        // sleep-polling (see `spawn_pump`). The pump keeps running until
        // `SeekComplete` below: a fixed refill could be eaten whole by the
        // seek-flush drain when the render thread lags under load.
        session.set_seek_target(500_000);
        session.send_seek(500_000);
        let stop = Arc::new(AtomicBool::new(false));
        let pump = spawn_pump(
            src_tx.clone(),
            Arc::new(AtomicU64::new(250)),
            Arc::clone(&stop),
        );
        let landed = seek_rx.recv_timeout(Duration::from_secs(120));
        assert!(landed.is_ok(), "seek never reached the decode source");
        assert_eq!(seek_count.load(Ordering::Relaxed), 1, "exactly one seek");

        // Exactly one SeekComplete with the requested position.
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let mut completes = 0usize;
        let mut saw_seek_complete = false;
        while std::time::Instant::now() < deadline {
            match event_bus.try_recv() {
                Some(EngineEvent::SeekComplete { position }) => {
                    saw_seek_complete = true;
                    assert_eq!(position, Duration::from_millis(500));
                    completes += 1;
                    // Keep draining briefly to catch duplicate emissions.
                    std::thread::sleep(Duration::from_millis(20));
                    while let Some(ev) = event_bus.try_recv() {
                        if let EngineEvent::SeekComplete { .. } = ev {
                            completes += 1;
                        }
                    }
                    break;
                }
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        assert!(saw_seek_complete, "expected exactly one SeekComplete event");
        assert_eq!(completes, 1, "SeekComplete must fire exactly once");

        // The seek is complete: stop the pump so the queue settles, then check
        // its contents. Every frame the pump sent carries pts >= 10.0.
        stop.store(true, Ordering::Release);
        let _ = pump.join();

        // The output queue must now hold only post-seek frames.
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while session.output_len() < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.output_len(), 3, "post-seek frames should be queued");
        let mut all_post_seek = true;
        while let Some(frame) = session.pop_output() {
            if frame.pts_seconds < 10.0 {
                all_post_seek = false;
            }
            session.recycle_sender().send(frame).unwrap();
        }
        assert!(
            all_post_seek,
            "output queue must not contain pre-seek frames after a seek"
        );
        assert_eq!(seek_count.load(Ordering::Relaxed), 1, "exactly one seek");

        // The pre-seek frames were dropped on the render thread (clear_and_drop).
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while session.recycled.load(Ordering::Relaxed) < recycled_baseline + 3
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            session.recycled.load(Ordering::Relaxed) >= recycled_baseline + 3,
            "pre-seek frames must be recycled after a seek"
        );

        // Unblock the decode thread (blocked in next_frame) so it reaches EOF
        // and can observe the shutdown command — otherwise join() would hang.
        drop(src_tx);
        session.shutdown();
    }

    /// Pacing: with a running clock, the first frame of a segment re-anchors
    /// the clock to its own PTS (presented immediately), but every subsequent
    /// frame must NOT reach the output queue before its PTS and MUST be
    /// presented once the clock passes it. Mirrors mpv's VO thread sleeping
    /// until `frame->pts + duration` (`vo.c` `vo_queue_frame` / `wait_until`).
    #[test]
    fn session_paces_frames_against_clock() {
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let source = Box::new(TestSource {
            rx: src_rx,
            seek_count: Arc::new(AtomicUsize::new(0)),
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let clock = Arc::new(MediaClock::new());
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&clock),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();
        clock.start(Duration::ZERO);

        // Let the threads settle, then feed two frames 0.6s apart:
        //   A pts=0.52 (re-anchors the clock, presents immediately)
        //   B pts=1.12 (must be held until the clock reaches it)
        std::thread::sleep(Duration::from_millis(50));
        src_tx.send(synth_frame(13)).unwrap();
        src_tx.send(synth_frame(28)).unwrap();

        // At t≈120ms the anchor frame is up but B must still be in the future.
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(
            session.output_len(),
            1,
            "frame B must not be presented before its PTS"
        );
        let first = session.pop_output().expect("anchor frame present");
        assert!((first.pts_seconds - 0.52).abs() < 1e-6, "anchor is frame A");

        // Once the clock passes B's PTS (0.6s after the anchor) it arrives.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while session.output_len() < 1 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.output_len(), 1, "paced frame B should now be up");
        let second = session.pop_output().unwrap();
        assert!(
            (second.pts_seconds - 1.12).abs() < 1e-6,
            "second frame is B"
        );
        assert!(
            second.pts_seconds > first.pts_seconds,
            "frames must present in PTS order"
        );

        // Unblock the decode thread (blocked in next_frame) and shut down.
        drop(src_tx);
        session.shutdown();
    }

    /// `clamp_seek_us` mirrors mpv's clamp semantics: negative targets clamp to
    /// 0 (`cmd_seek`, `command.c:5986-6025`) and targets past the end clamp to
    /// the duration (`get_playback_time`, `playloop.c:573-586`).
    #[test]
    fn clamp_seek_us_clamps_to_playable_range() {
        assert_eq!(clamp_seek_us(-5.0, Some(1_000_000)), 0);
        assert_eq!(clamp_seek_us(0.0, Some(1_000_000)), 0);
        assert_eq!(clamp_seek_us(0.25, Some(1_000_000)), 250_000);
        assert_eq!(clamp_seek_us(2.0, Some(1_000_000)), 1_000_000);
        assert_eq!(clamp_seek_us(50.0, Some(1_000_000)), 1_000_000);
        // Unknown duration → only the lower bound is enforced.
        assert_eq!(clamp_seek_us(-1.0, None), 0);
        assert_eq!(clamp_seek_us(123.0, None), 123_000_000);
    }

    /// Rapid seeks must coalesce into the last target (mpv `queue_seek`
    /// overwrites `mpctx->seek`, `playloop.c:454`): exactly one decoder seek,
    /// one `SeekComplete` positioned at the final target.
    ///
    /// Load-hardened: the decode loop only checks ctrl between frames, so the
    /// test must pump frames until the seek lands — but the pump must not be
    /// paced by sleeps or bounded by a tight wall-clock budget, both of which
    /// flaked under full-workspace parallel load (5 s deadline, "seek never
    /// coalesced"). Instead a feeder thread pumps with non-blocking sends
    /// (never stalled by a full channel, never paced by a sleep) while this
    /// thread rendezvous on the seek notification the source fires from inside
    /// `seek()`. Completion is logical (the seek observably happened), and the
    /// 120 s timeout is purely a failsafe against a genuine deadlock — orders
    /// of magnitude above any scheduling delay.
    ///
    /// The pump keeps running until `SeekComplete` is observed. That is load-
    /// bearing, not just convenient: `handle_seek_flush` drains the whole frame
    /// channel, including post-seek frames already forwarded. A fixed refill
    /// (the old "send 4 frames") can be swallowed entirely by that drain when
    /// the render thread lags under load, leaving the source exhausted and the
    /// seek uncompletable. Continuous pumping guarantees a frame arrives after
    /// any drain, so completion no longer depends on render/decode interleaving.
    #[test]
    fn session_coalesces_rapid_seeks() {
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let seek_count = Arc::new(AtomicUsize::new(0));
        let (seek_tx, seek_rx) = bounded::<()>(1);
        let source = Box::new(RendezvousSource {
            rx: src_rx,
            seek_count: Arc::clone(&seek_count),
            seek_notify: seek_tx,
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::new(MediaClock::new()),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();

        // Queue three seeks before any frame wakes the decode thread, so all
        // three sit in the ctrl channel together.
        session.set_seek_target(2_500_000);
        session.send_seek(500_000);
        session.send_seek(1_500_000);
        session.send_seek(2_500_000);

        // Pump frames until the decode loop picks up the coalesced ctrl batch.
        // See `spawn_pump`: no sleep pacing, no tight wall-clock budget; the
        // main thread rendezvous on the seek notification below.
        let next_n = Arc::new(AtomicU64::new(250));
        let stop = Arc::new(AtomicBool::new(false));
        let pump = spawn_pump(src_tx.clone(), Arc::clone(&next_n), Arc::clone(&stop));
        let coalesced = seek_rx.recv_timeout(Duration::from_secs(120));
        assert!(
            coalesced.is_ok(),
            "seek never coalesced: decode thread never picked up the ctrl batch"
        );
        assert_eq!(
            seek_count.load(Ordering::Relaxed),
            1,
            "three queued seeks must collapse into one decoder seek"
        );

        // Exactly one SeekComplete, positioned at the *last* target. The pump
        // keeps running until it is observed (see doc comment): a fixed refill
        // could be eaten whole by the seek-flush drain under render lag. The
        // 120 s bound is a failsafe only (`EventBus` offers `try_recv`, so this
        // stays a poll, but completion itself is interleaving-proof).
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let mut completes = 0usize;
        let mut saw = false;
        while std::time::Instant::now() < deadline {
            match event_bus.try_recv() {
                Some(EngineEvent::SeekComplete { position }) => {
                    assert_eq!(position, Duration::from_millis(2500));
                    saw = true;
                    completes += 1;
                    std::thread::sleep(Duration::from_millis(20));
                    while let Some(ev) = event_bus.try_recv() {
                        if let EngineEvent::SeekComplete { .. } = ev {
                            completes += 1;
                        }
                    }
                    break;
                }
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        assert!(saw, "expected a SeekComplete");
        assert_eq!(completes, 1, "SeekComplete must fire exactly once");

        // Stop the pump (its clone of src_tx dies with the thread), then shut
        // down. Decode exits via the ctrl Shutdown, not src disconnect.
        stop.store(true, Ordering::Release);
        let _ = pump.join();
        drop(src_tx);
        session.shutdown();
    }

    /// Regression test for the seek/pacing deadlock: a seek freezes the clock
    /// at its target, but the decode thread races up to `CAP` frames ahead, so
    /// a pre-seek frame can carry a PTS *beyond* the target. Without the
    /// `seek_in_flight` pacing gate such a frame is paced against the frozen
    /// clock forever, the render thread never reaches the `SeekFlush` marker
    /// behind it, and the seek never completes.
    #[test]
    fn session_seek_past_prefetch_does_not_deadlock() {
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let seek_count = Arc::new(AtomicUsize::new(0));
        let source = Box::new(TestSource {
            rx: src_rx,
            seek_count: Arc::clone(&seek_count),
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let clock = Arc::new(MediaClock::new());
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&clock),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();
        clock.start(Duration::ZERO);

        // Present three frames (pts 0.0 / 0.04 / 0.08) under normal pacing.
        for i in 0..3 {
            src_tx.send(synth_frame(i)).unwrap();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while session.output_len() < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.output_len(), 3, "pre-seek frames should be queued");

        // Simulate `engine_seek(0.12)`: freeze the clock at the target and arm
        // the pacing gate, exactly as the C layer does.
        clock.seek(Duration::from_micros(120_000));
        clock.pause();
        session.set_seek_target(120_000);
        session.begin_seek();
        session.send_seek(120_000);

        // A pre-seek frame already past the target (pts 0.40) sits ahead of the
        // flush marker in the frame channel. Before the fix this frame stalled
        // the render thread in `pace_frame` (the frozen clock never reaches
        // 0.40), so the `SeekFlush` behind it was never processed.
        src_tx.send(synth_frame(10)).unwrap();

        // Feed more frames until the decode loop picks up the ctrl seek and
        // pushes the flush marker (the decode loop only checks ctrl between
        // frames). The frame that lands the seek is consumed *before* the seek
        // is handled, so top up with a few more so the flush marker has
        // post-seek frames behind it.
        let mut n = 11u64;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while seek_count.load(Ordering::Relaxed) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "seek never reached the decode source"
            );
            src_tx.send(synth_frame(n)).unwrap();
            n += 1;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(seek_count.load(Ordering::Relaxed), 1);
        for _ in 0..4 {
            src_tx.send(synth_frame(n)).unwrap();
            n += 1;
        }

        // The first post-seek frame re-anchors the clock and completes the seek
        // with the requested position. A hang here (5s deadline) is the bug.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut saw = false;
        while std::time::Instant::now() < deadline {
            match event_bus.try_recv() {
                Some(EngineEvent::SeekComplete { position }) => {
                    assert_eq!(position, Duration::from_millis(120));
                    saw = true;
                    break;
                }
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        assert!(
            saw,
            "seek must complete despite a pre-seek frame past the target"
        );

        drop(src_tx);
        session.shutdown();
    }

    /// EOF must be surfaced by the *render* thread only after the final frame
    /// was presented (mpv STATUS_DRAINING→STATUS_EOF, `player/video.c:1092-1121`),
    /// not when the decoder merely runs dry. With a running clock and frames
    /// spaced 0.4s apart, no EOF may appear before the last frame's PTS.
    #[test]
    fn session_emits_eof_after_last_frame_presented() {
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let source = Box::new(TestSource {
            rx: src_rx,
            seek_count: Arc::new(AtomicUsize::new(0)),
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let clock = Arc::new(MediaClock::new());
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&clock),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();
        clock.start(Duration::ZERO);

        // Feed two frames whose PTS are 0.4s apart: A=0.20 (anchor), B=0.60.
        std::thread::sleep(Duration::from_millis(50));
        src_tx.send(synth_frame(5)).unwrap();
        src_tx.send(synth_frame(15)).unwrap();
        drop(src_tx);

        // Wait for the anchor frame to be presented (immediately, re-anchored).
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while session.output_len() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.output_len(), 1, "anchor frame presented");
        // B is 0.4s in the future, and the EOF marker is FIFO *behind* B, so no
        // EOF may be visible yet.
        let mut eof_yet = false;
        while let Some(ev) = event_bus.try_recv() {
            if matches!(ev, EngineEvent::EndOfFile) {
                eof_yet = true;
            }
        }
        assert!(
            !eof_yet,
            "EOF must not fire before the final frame is presented"
        );
        assert_eq!(session.output_len(), 1, "frame B must still be pacing");
        let first = session.pop_output().unwrap();
        assert!((first.pts_seconds - 0.20).abs() < 1e-6, "first frame is A");

        // Only once the clock passes B's PTS (0.6s) is B presented, and only
        // then does the render thread surface EndOfFile.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let eof = loop {
            if let Some(ev) = event_bus.try_recv() {
                if matches!(ev, EngineEvent::EndOfFile) {
                    break true;
                }
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(eof, "EndOfFile must fire after the last frame is presented");

        assert_eq!(
            session.output_len(),
            1,
            "both frames must have been presented"
        );
        assert_eq!(
            *state.lock(),
            PlaybackState::Ended,
            "state must be Ended at EOF"
        );
        let last = session.pop_output().unwrap();
        assert!((last.pts_seconds - 0.60).abs() < 1e-6, "final frame is B");
        assert!(session.pop_output().is_none(), "queue fully drained");

        session.shutdown();
    }

    /// Observed properties are flushed by the render thread on each tick:
    /// registering for `state` yields an initial event plus one per transition,
    /// with no duplicates (mpv `mpv_observe_property` + per-playloop flush,
    /// `mp_client_send_property_changes`). Drive the session to EOF (state
    /// Idle → Ended) and check exactly those two State events arrive.
    #[test]
    fn session_flushes_observed_property_changes() {
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let source = Box::new(TestSource {
            rx: src_rx,
            seek_count: Arc::new(AtomicUsize::new(0)),
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let clock = Arc::new(MediaClock::new());
        let properties = Arc::new(Mutex::new(PropertyRegistry::new()));
        properties.lock().observe(77, PropertyKind::State);

        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::clone(&properties),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&clock),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();

        // Feed two frames; the clock is never started, so `pace_frame` no-ops
        // and both present immediately, keeping this test cheap (no real-time
        // pacing) while still exercising the per-tick property flush.
        src_tx.send(synth_frame(5)).unwrap();
        src_tx.send(synth_frame(15)).unwrap();
        drop(src_tx);

        // Wait for the render thread to reach EOF (which sets state Ended).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(*state.lock(), PlaybackState::Ended) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "state never reached Ended"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Settle, then collect every State property event.
        std::thread::sleep(Duration::from_millis(50));
        let mut values: Vec<f64> = Vec::new();
        while let Some(ev) = event_bus.try_recv() {
            if let EngineEvent::PropertyChanged { id, kind, value } = ev {
                assert_eq!(id, 77, "event carries the observer id");
                assert_eq!(kind, PropertyKind::State);
                values.push(value);
            }
        }

        // Idle (initial, forced on observe) then Ended at EOF — each distinct
        // value emitted at most once.
        assert_eq!(
            values,
            vec![
                PlaybackState::Idle.to_c_code() as f64,
                PlaybackState::Ended.to_c_code() as f64,
            ],
            "expected initial State event then the EOF transition, no duplicates"
        );

        session.shutdown();
    }

    /// A `shutdown()` while the decode thread is blocked in `next_frame` must
    /// return promptly: the interrupt flag unblocks the source (for the FFmpeg
    /// path this is the `AVIOInterruptCB`, which aborts `av_read_frame`), the
    /// decode loop treats `DecodeError::Interrupted` as a clean stop, and
    /// `join` does not hang.
    #[test]
    fn session_shutdown_interrupts_blocked_source() {
        let interrupt = Arc::new(AtomicBool::new(false));
        let (src_tx, src_rx) = bounded::<HwFrame>(8);
        let source = Box::new(BlockingInterruptSource {
            rx: src_rx,
            interrupt: Arc::clone(&interrupt),
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::clone(&interrupt),
            Arc::new(MediaClock::new()),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );

        session.set_playing(true);
        session.spawn();

        // No frames are fed: the decode thread is blocked inside next_frame.
        // Give it a moment to reach the blocked state.
        std::thread::sleep(Duration::from_millis(100));

        // shutdown() sets the interrupt flag and must return within a bounded
        // time — a hang here would be the bug under test.
        let started = std::time::Instant::now();
        session.shutdown();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "shutdown blocked for {elapsed:?}: decode thread never left next_frame"
        );

        drop(src_tx);
    }

    /// Synthetic decoded audio frame: S16 stereo @ 48 kHz.
    fn synth_audio_frame(pts_us: i64, nb_samples: u32) -> AudioFrame {
        AudioFrame {
            pts_us,
            sample_rate: 48_000,
            channels: 2,
            sample_fmt: 1, // AV_SAMPLE_FMT_S16
            nb_samples,
            data: vec![0u8; (nb_samples * 2 * 2) as usize],
            frame_number: 0,
        }
    }

    /// [`AudioDecodeSource`] backed by a channel: blocks on
    /// `next_audio_frame` like a real decoder, reports EOF when the channel
    /// is disconnected. Tracks seeks like [`TestSource`] does for video.
    struct TestAudioSource {
        rx: Receiver<AudioFrame>,
        seek_count: Arc<AtomicUsize>,
    }

    impl AudioDecodeSource for TestAudioSource {
        fn next_audio_frame(&mut self) -> Result<Option<AudioFrame>, DecodeError> {
            match self.rx.recv() {
                Ok(frame) => Ok(Some(frame)),
                Err(_) => Ok(None),
            }
        }

        fn seek(&mut self, _target_us: i64) -> Result<(), DecodeError> {
            self.seek_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    fn attach_null_audio(
        session: &mut PlaybackSession,
        rx: Receiver<AudioFrame>,
        seek_count: Arc<AtomicUsize>,
        clock: &Arc<MediaClock>,
    ) {
        use engine_audio::NullBackend;
        let pump = AudioPump::new(Box::new(NullBackend::new()), Arc::clone(clock));
        session.attach_audio(Box::new(TestAudioSource { rx, seek_count }), pump);
    }

    /// Audio without video wiring is a no-op session: no pump, no progress.
    #[test]
    fn session_without_audio_reports_no_progress() {
        let (_src_tx, src_rx) = bounded::<HwFrame>(8);
        let source = Box::new(TestSource {
            rx: src_rx,
            seek_count: Arc::new(AtomicUsize::new(0)),
        });
        let session = PlaybackSession::new(
            source,
            Arc::new(EventBus::new(64)),
            Arc::new(Mutex::new(PlaybackState::Idle)),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            0,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::new(MediaClock::new()),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );
        assert!(!session.has_audio());
        assert_eq!(session.audio_frames_written(), None);
    }

    /// End-to-end audio flow on the decode thread: decoded frames reach the
    /// (null) backend, the progress counter observes them, and the audio
    /// tail keeps draining after video already hit EOF (the parked loop
    /// services audio while waiting for a seek or shutdown).
    #[test]
    fn session_pumps_audio_frames_to_backend() {
        let (vid_tx, vid_rx) = bounded::<HwFrame>(8);
        let (aud_tx, aud_rx) = bounded::<AudioFrame>(8);
        let source = Box::new(TestSource {
            rx: vid_rx,
            seek_count: Arc::new(AtomicUsize::new(0)),
        });

        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Idle));
        let clock = Arc::new(MediaClock::new());
        let mut session = PlaybackSession::new(
            source,
            Arc::clone(&event_bus),
            Arc::clone(&state),
            Arc::new(Mutex::new(PropertyRegistry::new())),
            1,
            1,
            Some(1_000_000),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&clock),
            Arc::new(Mutex::new(PlaybackParams::default())),
        );
        attach_null_audio(&mut session, aud_rx, Arc::new(AtomicUsize::new(0)), &clock);
        assert!(session.has_audio());

        session.set_playing(true);
        session.spawn();

        // One video frame, then video EOF. Three 100 ms audio frames whose
        // tail outlives the video stream.
        vid_tx.send(synth_frame(0)).unwrap();
        drop(vid_tx);
        for i in 0..3 {
            aud_tx
                .send(synth_audio_frame((i as i64) * 100_000, 4800))
                .unwrap();
        }
        drop(aud_tx);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if session.audio_frames_written() == Some(3) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "audio frames never reached the backend"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // No audio error may have fired (a decode error would warn and
        // unwire audio, failing the count above — but assert the bus carries
        // no audio warning explicitly).
        while let Some(ev) = event_bus.try_recv() {
            assert!(
                !matches!(ev, EngineEvent::Warning(_)),
                "unexpected warning during audio flow: {ev:?}"
            );
        }

        session.shutdown();
    }

    /// `do_seek` repositions the audio source, resets the pump (delay back
    /// to zero, queue empty), un-EOFs both sides, and still emits the
    /// video `SeekFlush` marker first. Deterministic: no threads, the
    /// decode thread under test is driven by hand.
    #[test]
    fn audio_seek_resets_pump_and_repositions_source() {
        use engine_audio::NullBackend;

        let (frame_tx, frame_rx) = bounded::<FrameMsg>(8);
        let (_ctrl_tx, ctrl_rx) = bounded::<PlaybackCommand>(8);
        let (_state_tx, state_rx) = bounded::<()>(1);
        let (_aud_tx, aud_rx) = bounded::<AudioFrame>(8);
        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Seeking));
        let clock = Arc::new(MediaClock::new());
        let shared = Arc::new(Shared {
            playing: AtomicBool::new(true),
            shutdown: AtomicBool::new(false),
            state: Arc::clone(&state),
            event_bus: Arc::clone(&event_bus),
            seek_target_us: AtomicI64::new(500_000),
            seek_in_flight: AtomicBool::new(true),
            clock: Arc::clone(&clock),
            properties: Arc::new(Mutex::new(PropertyRegistry::new())),
            duration_us: Some(1_000_000),
            params: Arc::new(Mutex::new(PlaybackParams::default())),
        });

        let video_seeks = Arc::new(AtomicUsize::new(0));
        let audio_seeks = Arc::new(AtomicUsize::new(0));
        let (_vid_tx, vid_rx) = bounded::<HwFrame>(8);

        // Pre-fill the pump with 200 ms of audio so the reset is observable.
        let mut pump = AudioPump::new(Box::new(NullBackend::new()), Arc::clone(&clock));
        pump.sync_playing(true);
        pump.feed(synth_audio_frame(0, 4800));
        pump.feed(synth_audio_frame(100_000, 4800));
        pump.poll_delay();
        assert!((pump.delay_seconds() - 0.2).abs() < 1e-9);

        let mut thread = DecodeThread {
            source: Box::new(TestSource {
                rx: vid_rx,
                seek_count: Arc::clone(&video_seeks),
            }),
            audio_source: Some(Box::new(TestAudioSource {
                rx: aud_rx,
                seek_count: Arc::clone(&audio_seeks),
            })),
            audio_pump: Some(pump),
            frame_tx,
            ctrl_rx,
            state_rx,
            shared,
            eof_reported: true,
            audio_eof_reported: true,
        };

        thread.do_seek(500_000);

        assert_eq!(video_seeks.load(Ordering::Relaxed), 1);
        assert_eq!(audio_seeks.load(Ordering::Relaxed), 1);
        assert!(!thread.eof_reported);
        assert!(!thread.audio_eof_reported);
        // Pump reset: device buffers cleared, queue empty, sync re-based.
        let pump = thread.audio_pump.as_mut().expect("pump wired");
        pump.poll_delay();
        assert_eq!(pump.delay_seconds(), 0.0);
        assert_eq!(pump.queued(), 0);
        assert_eq!(pump.written_pts_us(), 0);
        // The video flush marker still goes out on the FIFO channel.
        assert!(matches!(frame_rx.try_recv(), Ok(FrameMsg::SeekFlush)));
    }

    /// Test [`DecodeSource`] backed by a channel: blocks on `next_frame` like a
    /// real decoder, reports EOF when the channel is disconnected. Tracks how
    /// many times `seek` was called so tests can observe the seek arriving at
    /// the source.
    struct TestSource {
        rx: Receiver<HwFrame>,
        seek_count: Arc<AtomicUsize>,
    }

    /// Spawn a frame-pump thread for seek tests. The decode loop only checks
    /// ctrl between frames, so frames must flow until the seek lands — and must
    /// keep flowing until `SeekComplete` is observed, because
    /// `handle_seek_flush` drains the whole frame channel: a fixed refill can
    /// be swallowed whole when the render thread lags under load, leaving the
    /// source exhausted and the seek uncompletable. Sends park (up to 10 ms)
    /// instead of spinning when the channel is full, so the pump never burns a
    /// core under load; completion is always driven by rendezvous
    /// ([`RendezvousSource`]) or event observation, never by pump pacing.
    fn spawn_pump(
        src_tx: Sender<HwFrame>,
        next_n: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
    ) -> JoinHandle<()> {
        std::thread::Builder::new()
            .name("seek-test-pump".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let n = next_n.fetch_add(1, Ordering::Relaxed);
                    match src_tx.send_timeout(synth_frame(n), Duration::from_millis(10)) {
                        Ok(()) => {}
                        Err(crossbeam_channel::SendTimeoutError::Timeout(_)) => {}
                        // Decode thread gone: nothing left to pump for.
                        Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => return,
                    }
                }
            })
            .expect("failed to spawn pump thread")
    }

    /// [`TestSource`] plus a rendezvous: fires `seek_notify` from inside
    /// `seek()` so a test can block on the seek observably happening instead
    /// of sleep-polling a counter against a wall-clock deadline. Used by
    /// `session_coalesces_rapid_seeks`, which must survive full-workspace
    /// parallel test load.
    struct RendezvousSource {
        rx: Receiver<HwFrame>,
        seek_count: Arc<AtomicUsize>,
        seek_notify: Sender<()>,
    }

    impl DecodeSource for RendezvousSource {
        fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
            match self.rx.recv() {
                Ok(frame) => Ok(Some(frame)),
                Err(_) => Ok(None),
            }
        }

        fn seek(&mut self, _target_us: i64) -> Result<(), DecodeError> {
            self.seek_count.fetch_add(1, Ordering::Relaxed);
            // Non-blocking: the rendezvous must never stall the decode thread,
            // even if a second seek somehow arrived before the test collected
            // the first notification.
            let _ = self.seek_notify.try_send(());
            Ok(())
        }
    }

    /// A source whose `next_frame` blocks forever unless the shared interrupt
    /// flag is set — the synthetic equivalent of a decode thread stuck in
    /// FFmpeg I/O that the `AVIOInterruptCB` must abort.
    struct BlockingInterruptSource {
        rx: Receiver<HwFrame>,
        interrupt: Arc<AtomicBool>,
    }

    impl DecodeSource for BlockingInterruptSource {
        fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
            loop {
                match self.rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(frame) => return Ok(Some(frame)),
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                        if self.interrupt.load(Ordering::Acquire) {
                            return Err(DecodeError::Interrupted);
                        }
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return Ok(None),
                }
            }
        }

        fn seek(&mut self, _target_us: i64) -> Result<(), DecodeError> {
            Ok(())
        }
    }

    impl DecodeSource for TestSource {
        fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
            match self.rx.recv() {
                Ok(frame) => Ok(Some(frame)),
                Err(_) => Ok(None),
            }
        }

        fn seek(&mut self, _target_us: i64) -> Result<(), DecodeError> {
            self.seek_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    /// A seek to/past EOF queues `EndOfStream` behind the `SeekFlush` marker.
    /// The flush drain must surface that marker (state `Ended` + `EndOfFile`),
    /// not swallow it: a swallowed EOS leaves the state machine in `Seeking`
    /// with the decode thread parked post-EOF and no frame left to complete
    /// the seek (review finding TODO NEXT-1).
    #[test]
    fn seek_flush_preserves_eos_marker() {
        let (frame_tx, frame_rx) = bounded::<FrameMsg>(8);
        let (_recycle_tx, recycle_rx) = bounded::<OutputFrame>(16);
        let (_shutdown_tx, shutdown_rx) = bounded::<()>(1);
        let (_state_tx, state_rx) = bounded::<()>(1);
        let event_bus = Arc::new(EventBus::new(64));
        let state = Arc::new(Mutex::new(PlaybackState::Seeking));
        let clock = Arc::new(MediaClock::new());
        let shared = Arc::new(Shared {
            playing: AtomicBool::new(true),
            shutdown: AtomicBool::new(false),
            state: Arc::clone(&state),
            event_bus: Arc::clone(&event_bus),
            seek_target_us: AtomicI64::new(1_000_000),
            seek_in_flight: AtomicBool::new(true),
            clock: Arc::clone(&clock),
            properties: Arc::new(Mutex::new(PropertyRegistry::new())),
            duration_us: Some(1_000_000),
            params: Arc::new(Mutex::new(PlaybackParams::default())),
        });
        let mut render = RenderThread {
            frame_rx,
            recycle_rx,
            shutdown_rx,
            state_rx,
            output: Arc::new(OutputQueue::new(OUTPUT_QUEUE_DEPTH)),
            shared,
            renderer: Renderer::new(),
            awaiting_seek: false,
            anchor_pending: false,
            warned_error: false,
            recycled: Arc::new(AtomicUsize::new(0)),
            pushed: 0,
            clock,
        };

        // One early post-seek frame plus the segment's EOS, queued behind the
        // (already consumed) flush marker — the exact seek-to-EOF interleaving.
        frame_tx.send(FrameMsg::Frame(synth_frame(7))).unwrap();
        frame_tx.send(FrameMsg::EndOfStream).unwrap();
        render.handle_seek_flush();

        assert_eq!(*state.lock(), PlaybackState::Ended);
        assert!(
            !render.awaiting_seek,
            "EOS ends the segment: no seek is armed"
        );
        match event_bus.try_recv() {
            Some(EngineEvent::EndOfFile) => {}
            other => panic!("expected EndOfFile, got {other:?}"),
        }
    }

    /// Tier-3 probe order (docs/29 §2a slot beside the docs/14 Tier-0→1→2
    /// decode order): an attached pipeline wins; else an attached presenter;
    /// else the legacy passthrough. Pure — runs headlessly on every config.
    #[test]
    fn tier3_probe_order_prefers_gpu_then_cpu_then_passthrough() {
        assert_eq!(
            probe_present_tier(true, true),
            PresentTier::GpuUpload,
            "a GPU path never sinks to the CPU presenter"
        );
        assert_eq!(probe_present_tier(true, false), PresentTier::GpuUpload);
        assert_eq!(
            probe_present_tier(false, true),
            PresentTier::CpuPresent,
            "no pipeline + attached presenter selects Tier 3"
        );
        assert_eq!(probe_present_tier(false, false), PresentTier::Passthrough);
    }

    /// Tier-3 format gate (docs/14 §5 v1 gate): NV12/P010 accepted, everything
    /// else fails closed as `InteropError` so the caller falls through —
    /// never silent, never a panic. Runs headlessly on every config.
    #[test]
    fn tier3_format_gate_accepts_nv12_p010_only() {
        use engine_decode::CpuFrame;
        assert_eq!(
            tier3_upload_format(CpuFrame::PIX_FMT_NV12).expect("NV12"),
            Tier3Format::Nv12
        );
        assert_eq!(
            tier3_upload_format(CpuFrame::PIX_FMT_P010).expect("P010"),
            Tier3Format::P010
        );
        for pix_fmt in [0, 1, 22, 24, 157, 159, -1, 999] {
            let err = tier3_upload_format(pix_fmt).expect_err("must reject");
            assert!(
                matches!(err, EngineError::InteropError(_)),
                "wrong variant for pix_fmt {pix_fmt}: {err}"
            );
            assert!(
                err.to_string().contains("NV12/P010"),
                "diagnostic must name the gate: {err}"
            );
        }
    }

    /// Tier-3 argument routing (docs/29 §2a): `CpuFrame` planes/strides/dims
    /// reach the present-side `present_nv12` / `present_p010` entries verbatim
    /// — padded strides preserved, never re-derived. Runs headlessly on
    /// every config.
    #[test]
    fn tier3_present_args_route_planes_strides_dims() {
        use engine_decode::CpuFrame;
        let cpu = CpuFrame::new(
            8,
            4,
            CpuFrame::PIX_FMT_NV12,
            [vec![0x11u8; 12 * 4], vec![0x22u8; 12 * 2]],
            [12, 12],
            ColorMetadata::default(),
            777,
        )
        .expect("synthetic CpuFrame must validate");
        let (y_plane, y_stride, uv_plane, uv_stride, width, height) = tier3_present_args(&cpu);
        assert_eq!((y_stride, uv_stride, width, height), (12, 12, 8, 4));
        assert_eq!(y_plane.len(), 12 * 4);
        assert_eq!(uv_plane.len(), 12 * 2);
        assert!(y_plane.iter().all(|&b| b == 0x11));
        assert!(uv_plane.iter().all(|&b| b == 0x22));
    }

    /// Without an attached presenter the Tier-3 branch is unreachable and
    /// `render_software` keeps the legacy contract: passthrough succeeds,
    /// exactly one warn fires, the second frame stays silent. Runs on every
    /// config AND every `cpu-present` gate state (the presenter stays `None`
    /// until the Mode-B spawn wiring lands) — this is the "default builds
    /// behave exactly as before" pin.
    #[test]
    fn tier3_without_presenter_matches_legacy_passthrough() {
        let mut renderer = Renderer::new();
        #[cfg(feature = "cpu-present")]
        assert!(
            renderer.cpu_presenter.is_none(),
            "no spawn wiring yet: Tier-3 must stay disengaged"
        );
        assert!(!renderer.warned_software);
        let out = renderer
            .render_software(synth_frame(9))
            .expect("passthrough must succeed");
        assert!(renderer.warned_software);
        assert!(!out.native_handle.is_null());
        assert_eq!((out.width, out.height), (64, 48));
        assert_eq!(out.pts_seconds, 9.0 * 40_000.0 / 1_000_000.0);
        assert!(out.d3d_frame.is_none());
        assert!(out.recycle_drop.is_some());
        // Second frame: warned-once stays silent but still passes through.
        let out2 = renderer
            .render_software(synth_frame(10))
            .expect("passthrough must succeed");
        assert_eq!(out2.pts_seconds, 10.0 * 40_000.0 / 1_000_000.0);
    }

    /// `present_tier3` without an attached presenter fails clean (never a
    /// panic, never silent): the `InvalidState` names the missing attachment.
    /// The engage path with a live presenter is display-gated (no OS window
    /// in this VM — box remainder, never attempted here).
    #[cfg(feature = "cpu-present")]
    #[test]
    fn tier3_engage_without_presenter_fails_clean() {
        let mut renderer = Renderer::new();
        let err = renderer
            .present_tier3(&synth_frame(0))
            .err()
            .expect("must fail without a presenter");
        let msg = err.to_string();
        assert!(
            matches!(err, EngineError::InvalidState(_)),
            "wrong variant: {msg}"
        );
        assert!(
            msg.contains("no presenter"),
            "diagnostic must name the fix: {msg}"
        );
    }

    /// Contract the macOS `upload_readback_to_metal` tail relies on: the
    /// per-plane helper rejects null device/queue/texture pointers via its
    /// null guard before any dereference — fail-clean, never success, never
    /// a panic. Runs here against the stub arm (identical signature to the
    /// live arm, verified in `gpu-metal/src/upload.rs`); the macOS tail
    /// passes the same nulls until the Phase-3 device/cache wiring provides
    /// live handles. Never executes GPU work on any config.
    #[test]
    fn metal_upload_helper_nulls_fail_closed() {
        use engine_gpu_metal::upload::{
            blit_copy_for_plane, upload_plan_for_frame, upload_plane_to_texture, UploadPixelFormat,
        };

        let plan =
            upload_plan_for_frame(UploadPixelFormat::Nv12, 8, 4).expect("plan must validate");
        for plane in 0..2 {
            let copy = blit_copy_for_plane(&plan, plane).expect("plane < 2");
            let staging = vec![0u8; copy.source_bytes_per_image];
            assert!(
                !staging.is_empty(),
                "synthetic staging must be non-empty (dims are nonzero even)"
            );
            // SAFETY: `staging` holds exactly `source_bytes_per_image` live
            // bytes for the call duration; the three nulls are rejected by
            // the helper's guard before any dereference (both arms), so no
            // Metal work happens and no UB occurs.
            let err = unsafe {
                upload_plane_to_texture(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &copy,
                    staging.as_ptr(),
                )
            }
            .err()
            .expect("null handles must fail, never succeed");
            assert!(
                !err.to_string().is_empty(),
                "failure must carry a diagnostic"
            );
        }
    }
}
