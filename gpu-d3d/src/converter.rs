//! D3D11 video-processor converter: NV12 decode slice → BGRA backbuffer.
//!
//! Step 6 of `docs/22-d3d11-full-path-plan.md` §4 (Track C).
//!
//! Tier 0 hands out a raw NV12 texture and hand-written shaders are banned
//! (`docs/04-decisions.md` bind-don't-roll), so conversion is the D3D11 video
//! processor (`VideoProcessorBlt` from the decoder slice into the backbuffer —
//! OS API, not a hand-rolled shader; `docs/19` §1f).
//!
//! Oracle: mpv `video/filter/vf_d3d11vpp.c` — the SOLE caller of
//! `VideoProcessorBlt` in mpv's VO path (`:621-622`, a deint/scale/CSP
//! pre-VO filter). avio's use is a deliberate ban-compliant Tier-0
//! divergence (OS API instead of mpv's shader present path), recorded at
//! `docs/22` §2.3 so nobody "fixes" it toward shaders in Phase 4.
//! Per-step oracle cites live on the calls below.
//!
//! # Threading
//!
//! Every `ID3D11VideoContext` call in [`VideoConverter::blt`] runs under the
//! shared device's `ID3D11Multithread` lock (`D3dDevice::enter_device_lock`,
//! the Track-B one-sided-sharing finding: decode-thread and render-thread
//! context use must serialise on the device's own lock, never a private
//! mutex). Reference counting is thread-safe, so `Drop` may run anywhere.

use crate::{D3dDevice, D3dFrame, GpuD3dError};
use std::sync::atomic::{AtomicU64, Ordering};

// ── Shared-device borrow ────────────────────────────────────────────────────
//
// `D3dDevice::device_ptr` is a borrowed view (valid while `device` is alive).
// This is the same scoped AddRef/Release pattern as `swapchain.rs`'s private
// `borrow_device`: `from_raw_borrowed` performs no refcount change and its
// borrow carries no `Drop`; the single `clone` owns exactly one reference
// released at scope end, so no net refcount change outlives the call. It is
// duplicated here (not reused) because that helper is private to its module.
// Never `Interface::from_raw` here (owned-without-AddRef over-releases the
// caller by one — `docs/20` §1.3).

/// Clamp a converter extent to the 1x1 floor (mpv substitutes 1x1 for a
/// zero-sized window; a 0-extent enumerator desc is a creation failure).
#[cfg(all(target_os = "windows", feature = "d3d11"))]
fn clamp_extent(v: u32) -> u32 {
    v.max(1)
}

#[cfg(all(target_os = "windows", feature = "d3d11"))]
fn borrow_device(
    device: &D3dDevice,
) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Device, GpuD3dError> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::ID3D11Device;

    let raw = device.device_ptr();
    if raw.is_null() {
        return Err(GpuD3dError::DeviceCreate {
            hresult: crate::E_INVALIDARG,
            msg: "device pointer was null".into(),
        });
    }
    // SAFETY: `raw` is a live `ID3D11Device *` borrowed from `device`
    // (`device_ptr` contract), valid for the `&D3dDevice` borrow held by the
    // caller. One scoped AddRef/Release pair nets zero.
    let borrowed =
        unsafe { ID3D11Device::from_raw_borrowed(&raw) }.ok_or(GpuD3dError::DeviceCreate {
            hresult: crate::E_INVALIDARG,
            msg: "device pointer was null".into(),
        })?;
    Ok(borrowed.clone())
}

#[cfg(all(target_os = "windows", feature = "d3d11"))]
fn hr_to_u32(hr: i32) -> u32 {
    hr as u32
}

// ── Destination rectangle (DAR fit) ──────────────────────────────────────────
//
// The DAR-correct content rect the FFI present path computes per frame via
// `engine_decode::fit_content_rect` (mpv `aspect.c` fit, never crop, never
// stretch). Pixel unit is backbuffer pixels; `(x0, y0, x1, y1)` with the
// `x1`/`y1` edges exclusive, same convention as `fit_content_rect`.
//
// Policy: the video processor scales the full input frame into this rect
// (`VideoProcessorSetStreamDestRect`, stream 0, set per `blt`). Everything
// outside the rect is filled with the output background color (opaque black,
// set once at creation) — bars present as clear-colored, never as stale
// backbuffer contents, and no CPU clear pass or extra RTV work is needed.
// The rect path is format-agnostic (`docs/38` P010 note): it touches only
// stream/output state, never the NV12/P010 input-view selection.
//
// Oracle boundary: mpv sets a *source* rect (`vf_d3d11vpp.c:386`, full-frame
// `params.w/h` — libavcodec cannot crop left/top with hwaccel) and NO dest
// rect exists anywhere under `mpv/video/`. The dest-rect setters below are
// therefore an avio extension past the oracle: every extrapolated line is
// marked BOX-GATED and must be measured on the Windows box before any
// on-screen claim (`docs/20` rule). When the rect equals the backbuffer the
// extension is a no-op by construction (dest-rect stream state disabled,
// background fully covered), so full-frame behavior is byte-identical —
// pinned by the headless goldens in `tests` below.
//

/// Destination (content) rectangle in backbuffer pixels: `(x0, y0, x1, y1)`,
/// `x1`/`y1` exclusive. Produced by `engine_decode::fit_content_rect`.
pub type DestRect = (u32, u32, u32, u32);

/// True when `rect` covers the whole `out_w`×`out_h` backbuffer: the `blt`
/// then takes the legacy full-frame path (dest-rect stream state explicitly
/// disabled — the processor default — so output is byte-identical to the
/// pre-dest-rect behavior). Zero backbuffer extents floor to 1, matching
/// `fit_content_rect`'s clamp.
pub fn dest_rect_is_full_frame(rect: DestRect, out_w: u32, out_h: u32) -> bool {
    rect == (0, 0, out_w.max(1), out_h.max(1))
}

/// Validate + normalize `rect` against the `out_w`×`out_h` backbuffer for the
/// video processor: orders swapped corners, then requires a non-empty rect
/// fully inside the backbuffer. `Err` is fail-closed input for `blt` (clean
/// error, never a stretched or out-of-bounds Blt — the module's geometry
/// policy). `fit_content_rect` output always validates; anything else is a
/// caller bug.
pub fn normalize_dest_rect(
    rect: DestRect,
    out_w: u32,
    out_h: u32,
) -> Result<DestRect, &'static str> {
    let (ow, oh) = (out_w.max(1), out_h.max(1));
    let (x0, y0, x1, y1) = rect;
    let (l, r) = (x0.min(x1), x0.max(x1));
    let (t, b) = (y0.min(y1), y0.max(y1));
    if l >= r || t >= b {
        return Err("dest rect is empty (left >= right or top >= bottom)");
    }
    if r > ow || b > oh {
        return Err("dest rect extends outside the backbuffer");
    }
    Ok((l, t, r, b))
}

/// Convert a validated [`DestRect`] to the `RECT` the video-processor dest
/// setters take. Values are `i32` by API shape; validation above bounds them
/// by the backbuffer (legal dims never approach `i32::MAX`), so the casts
/// cannot overflow for any rect `blt` accepts.
#[cfg(all(target_os = "windows", feature = "d3d11"))]
fn dest_rect_to_win_rect(rect: DestRect) -> windows::Win32::Foundation::RECT {
    windows::Win32::Foundation::RECT {
        left: rect.0 as i32,
        top: rect.1 as i32,
        right: rect.2 as i32,
        bottom: rect.3 as i32,
    }
}

/// Functional Win8+ probe for `engine_create(D3D11)`.
///
/// QIs `ID3D11VideoDevice` off the shared device and `ID3D11VideoContext` off
/// its immediate context, then drops both (mpv `vf_d3d11vpp.c:771-782`:
/// QI video device → `GetImmediateContext` → QI video context). The video
/// interfaces do not exist before Windows 8, so a failure here is the
/// fail-closed OS gate — a clear error at create, never a black screen at
/// first present. This is a pure QI probe: no context *work* is issued, so
/// the device lock is not needed (AddRef/Release are thread-safe).
///
/// Deliberately NOT a `ID3D11Device1` (11.1) probe: mpv's render-side init
/// requires 11.1 (`hwdec_d3d11va.c:120-126`), but the baseline box reports FL
/// 11.0 (`docs/20` §5.4) and the converter path only needs the video
/// device/context interfaces probed here.
#[cfg(all(target_os = "windows", feature = "d3d11"))]
pub fn probe_video_support(device: &D3dDevice) -> Result<(), GpuD3dError> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::{ID3D11VideoContext, ID3D11VideoDevice};

    let d3d = borrow_device(device)?;
    let video_dev = d3d
        .cast::<ID3D11VideoDevice>()
        .map_err(|e| GpuD3dError::DeviceCreate {
            hresult: hr_to_u32(e.code().0),
            msg: format!(
                "ID3D11VideoDevice QI failed ({e}); D3D11 video processing \
                 needs Windows 8+ with video-capable drivers"
            ),
        })?;
    // SAFETY: `d3d` borrows the live device; `GetImmediateContext` only reads
    // the vtable (never QI the context — `docs/20` §1.2).
    let imm = unsafe { d3d.GetImmediateContext() }.map_err(|e| GpuD3dError::DeviceCreate {
        hresult: hr_to_u32(e.code().0),
        msg: format!("GetImmediateContext failed during video probe: {e}"),
    })?;
    let _video_ctx = imm
        .cast::<ID3D11VideoContext>()
        .map_err(|e| GpuD3dError::DeviceCreate {
            hresult: hr_to_u32(e.code().0),
            msg: format!(
                "ID3D11VideoContext QI failed ({e}); D3D11 video processing \
                 needs Windows 8+ with video-capable drivers"
            ),
        })?;
    drop(video_dev);
    Ok(())
}

/// Stub [`probe_video_support`] for non-Windows / non-`d3d11` builds.
///
/// Same name and signature so the (Windows-only) FFI wiring calls one API on
/// every config; always reports "not built".
#[cfg(not(all(target_os = "windows", feature = "d3d11")))]
pub fn probe_video_support(_device: &D3dDevice) -> Result<(), GpuD3dError> {
    Err(GpuD3dError::NotBuilt)
}

/// NV12 decode slice → BGRA backbuffer via the D3D11 video processor.
///
/// Bound to one input/output geometry at creation: the enumerator is created
/// per in/out size (mpv `recreate_video_proc`, `vf_d3d11vpp.c:279-287`), so a
/// geometry change means creating a new converter (see
/// [`VideoConverter::geometry_matches`]). Progressive H.264 needs no
/// past/future reference frames — `ppPastSurfaces`/`ppFutureSurfaces` stay
/// null and both counts stay 0 (mpv passes refs only for deint modes).
///
/// Owned COM handles drop with the struct; D3D11 refcounting is thread-safe.
#[cfg(all(target_os = "windows", feature = "d3d11"))]
pub struct VideoConverter {
    video_dev: windows::Win32::Graphics::Direct3D11::ID3D11VideoDevice,
    video_ctx: windows::Win32::Graphics::Direct3D11::ID3D11VideoContext,
    processor: windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessor,
    proc_enum: windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorEnumerator,
    in_width: u32,
    in_height: u32,
    out_width: u32,
    out_height: u32,
    /// `OutputFrame`/`InputFrameOrField` counter (mpv `p->output_seq`).
    frame_seq: AtomicU64,
}

// SAFETY: all context work runs under the device's own multithread lock
// (taken in `blt`), so concurrent `&self` use is serialised; the owned COM
// handles' AddRef/Release are thread-safe; `frame_seq` is atomic.
#[cfg(all(target_os = "windows", feature = "d3d11"))]
unsafe impl Send for VideoConverter {}
#[cfg(all(target_os = "windows", feature = "d3d11"))]
unsafe impl Sync for VideoConverter {}

/// Stub [`VideoConverter`] for non-Windows / non-`d3d11` builds.
///
/// Same API shape so callers compile on every config; every fallible entry
/// reports "not built".
#[cfg(not(all(target_os = "windows", feature = "d3d11")))]
pub struct VideoConverter {
    _priv: (),
}

#[cfg(all(target_os = "windows", feature = "d3d11"))]
impl VideoConverter {
    /// Create a converter for `in_w`×`in_h` NV12 input → `out_w`×`out_h`
    /// backbuffer output on the shared `device`.
    ///
    /// Chain (all QI'd/created off the shared device — single-device,
    /// no fences, `docs/19` §1f ordering note):
    /// `ID3D11VideoDevice` + `ID3D11VideoContext` (mpv `:771-782`) →
    /// enumerator for the geometry (mpv `:279-287`) → processor at rate
    /// index 0 → `AutoProcessingMode(FALSE)` (mpv `:390-393` — stops
    /// drivers from second-guessing the conversion) → explicit progressive
    /// frame format + NORMAL output rate → opaque-black output background
    /// (BOX-GATED extrapolation: no mpv oracle — mpv sets no dest rect, so
    /// it never needs a bar color; fills the pillarbox/letterbox area the
    /// per-`blt` dest rect leaves uncovered).
    pub fn create(
        device: &D3dDevice,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
    ) -> Result<Self, GpuD3dError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11VideoContext, ID3D11VideoDevice, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
            D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_RATE_NORMAL,
            D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL;

        let (in_w, in_h, out_w, out_h) = (
            clamp_extent(in_w),
            clamp_extent(in_h),
            clamp_extent(out_w),
            clamp_extent(out_h),
        );

        let d3d = borrow_device(device)?;
        let video_dev = d3d
            .cast::<ID3D11VideoDevice>()
            .map_err(|e| GpuD3dError::DeviceCreate {
                hresult: hr_to_u32(e.code().0),
                msg: format!("converter: ID3D11VideoDevice QI failed: {e}"),
            })?;
        // SAFETY: `d3d` borrows the live device; `GetImmediateContext` only
        // reads the vtable.
        let imm = unsafe { d3d.GetImmediateContext() }.map_err(|e| GpuD3dError::DeviceCreate {
            hresult: hr_to_u32(e.code().0),
            msg: format!("converter: GetImmediateContext failed: {e}"),
        })?;
        let video_ctx =
            imm.cast::<ID3D11VideoContext>()
                .map_err(|e| GpuD3dError::DeviceCreate {
                    hresult: hr_to_u32(e.code().0),
                    msg: format!("converter: ID3D11VideoContext QI failed: {e}"),
                })?;

        // mpv `recreate_video_proc` sets only frame format + the four
        // extents; rates stay zeroed. `Usage` zeroes to `DEFAULT`, whose
        // value equals `PLAYBACK_NORMAL` (0) — named explicitly so the
        // intent reads at the call site.
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 0,
                Denominator: 0,
            },
            InputWidth: in_w,
            InputHeight: in_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 0,
                Denominator: 0,
            },
            OutputWidth: out_w,
            OutputHeight: out_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: `video_dev` is live; `desc` is a fully initialised local.
        let proc_enum =
            unsafe { video_dev.CreateVideoProcessorEnumerator(&desc) }.map_err(|e| {
                GpuD3dError::DeviceCreate {
                    hresult: hr_to_u32(e.code().0),
                    msg: format!(
                        "CreateVideoProcessorEnumerator failed for \
                     {in_w}x{in_h} -> {out_w}x{out_h}: {e}"
                    ),
                }
            })?;
        // Rate index 0 is the default (NORMAL) slot; the stream is pinned to
        // NORMAL explicitly below, so a driver that orders extra rates first
        // still converts progressively.
        // SAFETY: `video_dev` and `proc_enum` are live.
        let processor = unsafe { video_dev.CreateVideoProcessor(&proc_enum, 0) }.map_err(|e| {
            GpuD3dError::DeviceCreate {
                hresult: hr_to_u32(e.code().0),
                msg: format!("CreateVideoProcessor failed: {e}"),
            }
        })?;

        // mpv `:390-393`. Void setters (no failure mode); stream 0 is the
        // only stream avio runs.
        // SAFETY: `video_ctx`/`processor` are live; the device lock is not
        // needed — these setters only record stream state, they issue no
        // immediate-context work (the Blt in `blt` takes the lock).
        unsafe {
            video_ctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            video_ctx.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            video_ctx.VideoProcessorSetStreamOutputRate(
                &processor,
                0,
                D3D11_VIDEO_PROCESSOR_OUTPUT_RATE_NORMAL,
                false,
                None,
            );
            // BOX-GATED extrapolation (no mpv oracle — see the dest-rect
            // policy note above): opaque-black output background so the bars
            // outside the per-`blt` dest rect present as clear-colored, never
            // stale backbuffer contents. `ycbcr = false` selects the RGBA
            // member; the backbuffer is BGRA8, so black is (0,0,0,1). Full-
            // frame Blts cover the whole output, so this changes nothing
            // when the dest rect equals the backbuffer. Void setter, no
            // failure mode; union construction only writes (never reads) the
            // inactive member, which is safe.
            let bg = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA {
                        R: 0.0,
                        G: 0.0,
                        B: 0.0,
                        A: 1.0,
                    },
                },
            };
            video_ctx.VideoProcessorSetOutputBackgroundColor(&processor, false, &bg);
        }

        Ok(Self {
            video_dev,
            video_ctx,
            processor,
            proc_enum,
            in_width: in_w,
            in_height: in_h,
            out_width: out_w,
            out_height: out_h,
            frame_seq: AtomicU64::new(0),
        })
    }

    /// Whether this converter was built for the given geometry. A `false`
    /// here means the present layer must create a new converter (mpv
    /// `recreate_video_proc`), never Blt across a geometry mismatch.
    pub fn geometry_matches(&self, in_w: u32, in_h: u32, out_w: u32, out_h: u32) -> bool {
        self.in_width == in_w
            && self.in_height == in_h
            && self.out_width == out_w
            && self.out_height == out_h
    }

    /// Convert one frame: decoder slice → backbuffer, under the device lock.
    ///
    /// `frame` supplies the NV12 texture (via [`D3dFrame::texture`]) and the
    /// array slice (via `subresource`); `backbuffer` must be a live
    /// `ID3D11Texture2D *` of exactly the output geometry. Input view carries
    /// `ArraySlice = subresource` (mpv `:505-523`, where the slice rides in
    /// `planes[1]`); output view is plain `TEXTURE2D` on the backbuffer (mpv
    /// `:598-608`); then `VideoProcessorBlt` with a single enabled stream,
    /// no past/future refs (mpv `:621-622`). Both views drop at scope end
    /// (mpv's `cleanup` parity).
    ///
    /// `dest_rect` is the DAR-correct content rect in backbuffer pixels
    /// (`engine_decode::fit_content_rect`, threaded in by the FFI present
    /// path). It is applied per Blt via `VideoProcessorSetStreamDestRect`
    /// on stream 0 — BOX-GATED extrapolation, no mpv oracle (mpv sets only
    /// a source rect, `vf_d3d11vpp.c:386`; no dest rect exists under
    /// `mpv/video/`). The source rect stays default (full input frame): the
    /// input slice is always exactly the converter's input geometry
    /// (checked below), so there is nothing to crop. When `dest_rect`
    /// equals the backbuffer the dest-rect state is explicitly disabled —
    /// the processor default — so the Blt sees identical stream state as
    /// the pre-dest-rect path (byte-identical full-frame behavior, pinned
    /// by the headless goldens below). An invalid rect (empty or outside
    /// the backbuffer) is a clean error, never a stretched frame.
    ///
    /// Fail-closed: geometry mismatch (input or backbuffer) is a clean error
    /// telling the caller to recreate — never a stretched frame.
    ///
    /// # Safety
    ///
    /// `backbuffer` must be null or a live `ID3D11Texture2D *` on the same
    /// device. Null is a clean error; anything else non-live is UB per the
    /// usual COM contract (`docs/20` §3.2).
    pub unsafe fn blt(
        &self,
        device: &D3dDevice,
        frame: &D3dFrame,
        backbuffer: *mut std::ffi::c_void,
        dest_rect: DestRect,
    ) -> Result<(), GpuD3dError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Resource, ID3D11Texture2D, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
            D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
            D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
            D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VPIV_DIMENSION_TEXTURE2D,
            D3D11_VPOV_DIMENSION_TEXTURE2D,
        };

        // Every immediate-context call below runs inside this guard (Track-B
        // finding). `None` only when creation tolerated a lockless device —
        // fail closed rather than Blting unsynchronised.
        let _guard = device.enter_device_lock();
        if _guard.is_none() {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_FAIL,
                msg: "device has no ID3D11Multithread lock; refusing unsynchronised VideoProcessorBlt"
                    .into(),
            });
        }

        let texture = frame.texture().ok_or_else(|| GpuD3dError::DeviceCreate {
            hresult: crate::E_INVALIDARG,
            msg: "converter: frame carries no owned D3D11 texture (borrowed handle, not an import)"
                .into(),
        })?;
        if frame.width != self.in_width || frame.height != self.in_height {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: format!(
                    "converter: frame is {}x{} but this converter was built for \
                     {}x{} input — recreate it (mpv recreate_video_proc)",
                    frame.width, frame.height, self.in_width, self.in_height,
                ),
            });
        }
        if backbuffer.is_null() {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "converter: backbuffer was null".into(),
            });
        }
        // SAFETY: caller contract — live texture or null (null checked
        // above). Scoped AddRef/Release pair nets zero (borrow pattern above).
        let backbuffer_borrowed = unsafe { ID3D11Texture2D::from_raw_borrowed(&backbuffer) }
            .ok_or(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "converter: backbuffer was null".into(),
            })?;
        let backbuffer_tex: ID3D11Texture2D = backbuffer_borrowed.clone();

        // The backbuffer must be exactly the output geometry — no rects are
        // set, so anything else would Blt out of bounds or letterbox by
        // accident. `GetDesc` is authoritative (frame.rs precedent).
        let mut bb_desc = std::mem::MaybeUninit::<
            windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC,
        >::zeroed();
        // SAFETY: `backbuffer_tex` is live; `GetDesc` fully initialises it.
        unsafe { backbuffer_tex.GetDesc(bb_desc.as_mut_ptr()) };
        // SAFETY: initialised by the `GetDesc` call above.
        let bb_desc = unsafe { bb_desc.assume_init() };
        if bb_desc.Width != self.out_width || bb_desc.Height != self.out_height {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: format!(
                    "converter: backbuffer is {}x{} but this converter outputs \
                     {}x{} — recreate it",
                    bb_desc.Width, bb_desc.Height, self.out_width, self.out_height,
                ),
            });
        }

        // Explicit `Resource` casts (rather than relying on `Param`
        // conversions): the view-creation methods take `Param<ID3D11Resource>`
        // and a QI'd handle leaves no doubt about the type.
        let src_resource: ID3D11Resource =
            texture.cast().map_err(|e| GpuD3dError::DeviceCreate {
                hresult: hr_to_u32(e.code().0),
                msg: format!("converter: input texture QI ID3D11Resource failed: {e}"),
            })?;
        let dst_resource: ID3D11Resource =
            backbuffer_tex
                .cast()
                .map_err(|e| GpuD3dError::DeviceCreate {
                    hresult: hr_to_u32(e.code().0),
                    msg: format!("converter: backbuffer QI ID3D11Resource failed: {e}"),
                })?;

        // mpv `:505-523`: `ViewDimension = TEXTURE2D`,
        // `Texture2D.ArraySlice = planes[1]` (our `subresource`).
        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: frame.subresource,
                },
            },
        };
        let mut in_view = None;
        // SAFETY: `video_dev`/`src_resource` live; `in_desc` initialised.
        unsafe {
            self.video_dev.CreateVideoProcessorInputView(
                &src_resource,
                &self.proc_enum,
                &in_desc,
                Some(&mut in_view),
            )
        }
        .map_err(|e| GpuD3dError::DeviceCreate {
            hresult: hr_to_u32(e.code().0),
            msg: format!(
                "CreateVideoProcessorInputView failed (slice {}): {e}",
                frame.subresource
            ),
        })?;
        let in_view = in_view.ok_or(GpuD3dError::DeviceCreate {
            hresult: crate::E_FAIL,
            msg: "CreateVideoProcessorInputView succeeded but returned no view".into(),
        })?;

        // mpv `:598-608`: `ViewDimension = TEXTURE2D` on the output texture.
        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut out_view = None;
        // SAFETY: `video_dev`/`dst_resource` live; `out_desc` initialised.
        unsafe {
            self.video_dev.CreateVideoProcessorOutputView(
                &dst_resource,
                &self.proc_enum,
                &out_desc,
                Some(&mut out_view),
            )
        }
        .map_err(|e| GpuD3dError::DeviceCreate {
            hresult: hr_to_u32(e.code().0),
            msg: format!("CreateVideoProcessorOutputView failed: {e}"),
        })?;
        let out_view = out_view.ok_or(GpuD3dError::DeviceCreate {
            hresult: crate::E_FAIL,
            msg: "CreateVideoProcessorOutputView succeeded but returned no view".into(),
        })?;

        // Dest rect (DAR fit): validated + normalised here so the setter
        // below can never see an empty or out-of-bounds rect. `None` is the
        // full-frame path — dest-rect state explicitly disabled, the
        // processor default, hence byte-identical to the pre-dest-rect Blt.
        // BOX-GATED: mpv has no dest-rect call to port (source rect only,
        // `vf_d3d11vpp.c:386`); measure on the box before any on-screen
        // claim. Format-agnostic by construction: stream/output state only,
        // independent of the NV12/P010 input-view selection above.
        let dest = if dest_rect_is_full_frame(dest_rect, self.out_width, self.out_height) {
            None
        } else {
            Some(
                normalize_dest_rect(dest_rect, self.out_width, self.out_height).map_err(|why| {
                    GpuD3dError::DeviceCreate {
                        hresult: crate::E_INVALIDARG,
                        msg: format!(
                            "converter: dest rect {dest_rect:?} invalid for \
                             {}x{} backbuffer ({why}) — refusing stretched blt",
                            self.out_width, self.out_height,
                        ),
                    }
                })?,
            )
        };

        // mpv `:621-622`: single enabled stream, `OutputIndex = 0`,
        // frame counter, no past/future refs (progressive H.264).
        let seq = self.frame_seq.fetch_add(1, Ordering::Relaxed);
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM::default();
        stream.Enable = true.into();
        stream.OutputIndex = 0;
        stream.InputFrameOrField = seq as u32;
        stream.PastFrames = 0;
        stream.FutureFrames = 0;
        stream.pInputSurface = std::mem::ManuallyDrop::new(Some(in_view));
        // Dest-rect stream state is set per Blt (not at creation): the rect
        // can change per frame without a converter rebuild, so every Blt
        // must be self-describing. Void setters, no failure mode; under the
        // device lock with the Blt below. `None` (full-frame) re-asserts
        // disabled — a no-op against the processor default, which is what
        // keeps the full-frame path byte-identical.
        // SAFETY: `processor` is live; the `RECT` (if any) is a local fully
        // initialised before the call and only borrowed for it.
        match dest {
            Some(r) => {
                let win_rect = dest_rect_to_win_rect(r);
                unsafe {
                    self.video_ctx.VideoProcessorSetStreamDestRect(
                        &self.processor,
                        0,
                        true,
                        Some(&win_rect),
                    )
                };
            }
            None => unsafe {
                self.video_ctx
                    .VideoProcessorSetStreamDestRect(&self.processor, 0, false, None)
            },
        }
        // SAFETY: `processor`/`out_view` live; `stream` borrows the input
        // view above; the device lock serialises this against decode-thread
        // context use. `VideoProcessorBlt` takes a slice, count implicit
        // (`docs/22` §3).
        unsafe {
            self.video_ctx
                .VideoProcessorBlt(&self.processor, &out_view, seq as u32, &[stream])
        }
        .map_err(|e| GpuD3dError::DeviceCreate {
            hresult: hr_to_u32(e.code().0),
            msg: format!("VideoProcessorBlt failed: {e}"),
        })?;
        // `stream.pInputSurface` is `ManuallyDrop` (the struct owns no
        // refcount action); `in_view`'s reference releases when `stream`
        // drops here. `out_view` drops at scope end — mpv `cleanup` parity.
        Ok(())
    }
}

#[cfg(not(all(target_os = "windows", feature = "d3d11")))]
impl VideoConverter {
    /// Stub [`VideoConverter::create`] — always "not built".
    pub fn create(
        _device: &D3dDevice,
        _in_w: u32,
        _in_h: u32,
        _out_w: u32,
        _out_h: u32,
    ) -> Result<Self, GpuD3dError> {
        Err(GpuD3dError::NotBuilt)
    }

    /// Stub [`VideoConverter::geometry_matches`] — no geometry exists.
    pub fn geometry_matches(&self, _in_w: u32, _in_h: u32, _out_w: u32, _out_h: u32) -> bool {
        false
    }

    /// Stub [`VideoConverter::blt`] — always "not built".
    ///
    /// # Safety
    ///
    /// Same contract as the real entry (null-checked, never dereferenced
    /// here); kept identical so callers compile on every config.
    pub unsafe fn blt(
        &self,
        _device: &D3dDevice,
        _frame: &D3dFrame,
        _backbuffer: *mut std::ffi::c_void,
        _dest_rect: DestRect,
    ) -> Result<(), GpuD3dError> {
        Err(GpuD3dError::NotBuilt)
    }
}

// ── Error-variant note ──────────────────────────────────────────────────────
//
// All converter failures reuse `GpuD3dError::DeviceCreate { hresult, msg }`:
// the enumerator, processor, and both views are all created off the shared
// device, and every failure carries the real HRESULT — so "device creation"
// here reads as "device-child creation", never a bare code. A dedicated
// `VideoProcessor` variant would need `lib.rs` (error enum) changes outside
// this module's ownership; revisit if a caller needs to match on it.

#[cfg(test)]
mod tests {
    /// The 1x1 floor must hold: a zero extent is a creation failure, not a
    /// degenerate enumerator (swapchain.rs 1x1 precedent). Runs on the
    /// Windows box (verify.ps1-gated); the stub build has no device-bound
    /// values to test against, so there is deliberately no stub test here —
    /// a test that cannot fail is worse than none (`docs/20` §3.4).
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    #[test]
    fn content_desc_floors_zero_extents() {
        assert_eq!(super::clamp_extent(0), 1);
        assert_eq!(super::clamp_extent(1920), 1920);
    }

    // ── Dest-rect geometry (headless, runs on every config) ──────────────
    //
    // These pin the pure decision logic the real `blt` applies before
    // touching the video processor: which rects take the legacy full-frame
    // path (dest-rect state disabled → byte-identical output) and which
    // enable the dest rect, plus the fail-closed validation. Vectors mirror
    // `engine_decode::fit_content_rect` outputs (the sole producer) without
    // depending on that crate — this crate's contract is rect-in/geometry-
    // out, whatever computed the rect.

    use super::{dest_rect_is_full_frame, normalize_dest_rect};

    /// Pillarbox: square 1080x1080 content in a 1280x720 backbuffer (the
    /// box symptom file) fits to `(280, 0, 1000, 720)` — 720x720 centred,
    /// 280px bars left/right. Must enable the dest path and survive
    /// normalisation unchanged.
    #[test]
    fn dest_rect_pillarbox_vector() {
        let rect = (280, 0, 1000, 720);
        assert!(!dest_rect_is_full_frame(rect, 1280, 720));
        assert_eq!(normalize_dest_rect(rect, 1280, 720), Ok(rect));
    }

    /// Letterbox: 1920x1080 content in a 640x480 backbuffer fits to
    /// `(0, 60, 640, 420)` — full width, bars top/bottom. Must enable the
    /// dest path and survive normalisation unchanged.
    #[test]
    fn dest_rect_letterbox_vector() {
        let rect = (0, 60, 640, 420);
        assert!(!dest_rect_is_full_frame(rect, 640, 480));
        assert_eq!(normalize_dest_rect(rect, 640, 480), Ok(rect));
    }

    /// Identity goldens: a rect equal to the backbuffer disables the dest
    /// path (legacy full-frame Blt, byte-identical). Any off-by-one here
    /// would stretch 1:1 content or skip the rect for DAR content, so the
    /// exact tuples are pinned.
    #[test]
    fn dest_rect_identity_disables_dest_path() {
        assert!(dest_rect_is_full_frame((0, 0, 1280, 720), 1280, 720));
        assert!(dest_rect_is_full_frame((0, 0, 1920, 1080), 1920, 1080));
        assert!(dest_rect_is_full_frame((0, 0, 1080, 1080), 1080, 1080));
        // Zero backbuffer extents floor to 1x1 (fit_content_rect clamp
        // parity): the 1x1 rect is full-frame there.
        assert!(dest_rect_is_full_frame((0, 0, 1, 1), 0, 0));
        // A single bar pixel anywhere enables the dest path.
        assert!(!dest_rect_is_full_frame((1, 0, 1280, 720), 1280, 720));
        assert!(!dest_rect_is_full_frame((0, 0, 1279, 720), 1280, 720));
        assert!(!dest_rect_is_full_frame((0, 1, 1280, 720), 1280, 720));
        assert!(!dest_rect_is_full_frame((0, 0, 1280, 719), 1280, 720));
    }

    /// 1:1-unchanged goldens: normalisation is the identity for every rect
    /// `fit_content_rect` can produce (full-frame included), so the
    /// `VideoProcessorSetStreamDestRect` call sees exactly the computed fit
    /// — no silently shifted bars.
    #[test]
    fn dest_rect_normalize_is_identity_for_legal_rects() {
        assert_eq!(
            normalize_dest_rect((0, 0, 1280, 720), 1280, 720),
            Ok((0, 0, 1280, 720))
        );
        assert_eq!(
            normalize_dest_rect((280, 0, 1000, 720), 1280, 720),
            Ok((280, 0, 1000, 720))
        );
        assert_eq!(
            normalize_dest_rect((0, 60, 640, 420), 640, 480),
            Ok((0, 60, 640, 420))
        );
        // Odd-remainder centring (floor halves, extra pixel bottom/right)
        // passes through untouched.
        assert_eq!(
            normalize_dest_rect((240, 0, 1680, 1080), 1920, 1080),
            Ok((240, 0, 1680, 1080))
        );
    }

    /// Fail-closed goldens: empty or out-of-bounds rects never reach the
    /// processor — `blt` turns these into clean errors, never a stretched
    /// or out-of-bounds Blt.
    #[test]
    fn dest_rect_invalid_rects_rejected() {
        // Empty: zero width / zero height.
        assert!(normalize_dest_rect((100, 100, 100, 100), 1280, 720).is_err());
        assert!(normalize_dest_rect((0, 0, 1280, 0), 1280, 720).is_err());
        // Outside the backbuffer on any edge.
        assert!(normalize_dest_rect((0, 0, 1281, 720), 1280, 720).is_err());
        assert!(normalize_dest_rect((0, 0, 1280, 721), 1280, 720).is_err());
        // Swapped corners normalise (order, don't reject): a transposed
        // producer still presents the intended rect.
        assert_eq!(
            normalize_dest_rect((1000, 720, 280, 0), 1280, 720),
            Ok((280, 0, 1000, 720))
        );
    }
}
