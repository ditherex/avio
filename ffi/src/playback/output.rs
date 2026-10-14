use std::collections::VecDeque;
use std::os::raw::c_void;

use engine_decode::{ColorMetadata, CropRect, FrameOrientation, SampleAspectRatio};
use engine_gpu_d3d::D3dFrame;
use parking_lot::Mutex;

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
