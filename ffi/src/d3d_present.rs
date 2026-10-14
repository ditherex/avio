use std::os::raw::{c_int, c_void};

use engine_core::EngineError;

use crate::context::EngineCtx;
use crate::frame::EngineFrame;
use crate::support::ffi_guard;

impl EngineCtx {
    /// Pixel-2 present tail (real stack only): blit the frame's decoder
    /// texture to the attached swapchain backbuffer and `Present(1)`.
    ///
    /// Lock order is fixed device → swapchain → converter (this is the only
    /// site that takes more than one, so no inversion is possible). The
    /// converter builds lazily on first present and rebuilds whenever the
    /// frame/swapchain geometry drifts (fail-closed, never stretched).
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    fn present_d3d11_frame_internal(&self, frame: &EngineFrame) -> c_int {
        let Some(out) = frame.recycle.frame.as_ref() else {
            self.set_error(&EngineError::InvalidState(
                "engine_d3d11_present_frame: frame carries no backing output".into(),
            ));
            return -1;
        };
        let Some(d3d) = out.d3d_frame.as_ref() else {
            self.set_error(&EngineError::InvalidState(
                "engine_d3d11_present_frame: frame is not a D3D11 frame".into(),
            ));
            return -1;
        };
        let device_guard = self.d3d11_device.lock();
        let Some(device) = device_guard.as_ref() else {
            self.set_error(&EngineError::InvalidState(
                "engine_d3d11_present_frame: no shared device".into(),
            ));
            return -1;
        };
        let swap_guard = self.d3d11_swapchain.lock();
        let Some(swapchain) = swap_guard.as_ref() else {
            self.set_error(&EngineError::InvalidState(
                "engine_d3d11_present_frame: no window attached — call engine_d3d11_attach_window first"
                    .into(),
            ));
            return -1;
        };
        let (sw, sh) = (swapchain.width(), swapchain.height());
        let mut conv_guard = self.d3d11_converter.lock();
        // SAR/DAR sizing (aspect agent) → dest-rect consumption.
        //
        // The converter is built at container dims, but the Blt below no
        // longer blits full-frame by design: the DAR-correct content rect
        // for this frame is computed here (pure, headless-tested
        // `fit_content_rect`) and threaded into `present_frame` → the
        // converter's per-Blt stream dest rect, so SAR≠1:1 content
        // pillarboxes/letterboxes instead of stretching (the 1080x1080-WebM
        // symptom). mpv derives the same display size from SAR
        // (`mp_image_params_get_dsize`, `../mpv/video/mp_image.c:779-795`)
        // and fits it into the window keep-aspect (`mp_get_src_dst_rects`,
        // `../mpv/video/out/aspect.c:128-221`); mpv's D3D11 path sets a
        // *source* rect (`vf_d3d11vpp.c:386`) but no dest rect anywhere
        // under `../mpv/video/`, so the dest-rect application itself is an
        // avio extension past the oracle — box-gated per `docs/20`
        // (converter.rs marks the extrapolated lines).
        //
        // Computed on every present (cheap pure fn): the rect can change
        // per frame without a converter rebuild, and the converter applies
        // it per Blt. 1:1/unspecified SAR yields the full rect — the
        // converter then disables the dest-rect state and Blts exactly as
        // before, no behaviour change. The debug report below runs only on
        // converter (re)build, never per frame, so the box run can compare
        // intent vs PNG without log spam.
        let (dw, dh) = out.sar.display_size(d3d.width, d3d.height);
        let fit = engine_decode::fit_content_rect(dw, dh, sw, sh);
        let stale = conv_guard
            .as_ref()
            .map(|c| !c.geometry_matches(d3d.width, d3d.height, sw, sh))
            .unwrap_or(true);
        if stale {
            if fit != (0, 0, sw.max(1), sh.max(1)) {
                tracing::debug!(
                    coded_w = d3d.width,
                    coded_h = d3d.height,
                    sar_num = out.sar.num,
                    sar_den = out.sar.den,
                    display_w = dw,
                    display_h = dh,
                    swap_w = sw,
                    swap_h = sh,
                    fit_rect = ?fit,
                    "DAR-correct content rect differs from full backbuffer \
                     (consumed as the VideoProcessor dest rect)"
                );
            }
            match VideoConverter::create(device, d3d.width, d3d.height, sw, sh) {
                Ok(c) => *conv_guard = Some(c),
                Err(e) => {
                    self.set_error(&e.into());
                    return -1;
                }
            }
        }
        let converter = conv_guard.as_ref().expect("converter just built");
        match swapchain.present_frame(device, converter, d3d, 1, fit) {
            Ok(()) => 0,
            Err(e) => {
                self.set_error(&e.into());
                -1
            }
        }
    }
}

/// Attach a Win32 window to the D3D11 session (Pixel-2 present tail).
///
/// Creates (or re-creates) the DXGI flip-model swapchain for `hwnd` at
/// `width` x `height` on the shared device and drops any cached converter
/// (geometry changed — it rebuilds lazily on first present). The swapchain
/// lives in the context until the next attach or destroy.
///
/// Returns 0 on success, negative on error: `-100` on null ctx / null hwnd,
/// `-1` on failure with a diagnostic via `engine_last_error` (no device,
/// no `d3d11` stack, DXGI failure). Presenting is
/// [`engine_d3d11_present_frame`]; the window is never owned (no
/// `MakeWindowAssociation` side effects beyond mpv's documented set).
///
/// # Safety
///
/// `hwnd` must be null or a live `HWND` (`*mut c_void` so the FFI surface
/// never names a windowing type — docs/22 §3). Anything else is UB per the
/// usual COM contract.
#[no_mangle]
pub unsafe extern "C" fn engine_d3d11_attach_window(
    ctx: *mut EngineCtx,
    hwnd: *mut c_void,
    width: u32,
    height: u32,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if hwnd.is_null() {
            ctx.set_error(&EngineError::InvalidState(
                "engine_d3d11_attach_window: hwnd was null".into(),
            ));
            return -100;
        }
        #[cfg(all(target_os = "windows", feature = "d3d11"))]
        {
            let device_guard = ctx.d3d11_device.lock();
            let Some(device) = device_guard.as_ref() else {
                ctx.set_error(&EngineError::InvalidState(
                    "engine_d3d11_attach_window: no shared device — engine_create(D3D11) was not used"
                        .into(),
                ));
                return -1;
            };
            // DXGI permits exactly ONE swapchain per (HWND, device) pair at a
            // time. Creating a second while the first is still alive returns
            // E_ACCESSDENIED (0x80070005) -- verified on the Intel HD 2500 box,
            // where winit's `Resized` event re-attaches and the old swapchain
            // was still held here:
            //
            //     re-attach on resize failed ... CreateSwapChainForHwnd failed
            //     (FLIP_DISCARD: Access is denied. (0x80070005);
            //      FLIP_SEQUENTIAL retry: Access is denied. (0x80070005))
            //
            // The release has to happen BEFORE the create. Assigning the new
            // value over the old one afterwards is too late: the failing call
            // never gets that far. Lock order is device -> swapchain ->
            // converter, matching `present_d3d11_frame_internal`.
            {
                let previous = ctx.d3d11_swapchain.lock().take();
                // ClearState() unbinds everything the immediate context still
                // references: output views, SRVs, the render-target and
                // depth-stencil targets, and every shader-stage binding. A
                // binding left pointing at the old backbuffer keeps a
                // reference alive and makes the drop below ineffective, which
                // is how DXGI ends up reporting outstanding references.
                // Flush() then drains the command stream so nothing can
                // re-establish one.
                //
                // Cheap insurance, not a substitute for the drop: the drop is
                // what actually releases the swapchain's refcount.
                //
                // SAFETY: `device` is a live ID3D11Device owned by the ctx, so
                // its immediate context is valid and per-device. We already
                // hold `ctx.d3d11_device`, the stricter side of the lock.
                unsafe {
                    device.context().ClearState();
                    device.context().Flush();
                }
                drop(previous);
                // The converter is built against the old backbuffer geometry,
                // so it must go with it.
                *ctx.d3d11_converter.lock() = None;
            }
            match DxgiSwapchain::create_or_resize(device, hwnd, width, height) {
                Ok(swapchain) => {
                    *ctx.d3d11_swapchain.lock() = Some(swapchain);
                    *ctx.d3d11_converter.lock() = None;
                    0
                }
                Err(e) => {
                    ctx.set_error(&e.into());
                    -1
                }
            }
        }
        #[cfg(not(all(target_os = "windows", feature = "d3d11")))]
        {
            let _ = (hwnd, width, height);
            ctx.set_error(&EngineError::GpuError {
                backend: "d3d".into(),
                msg: "D3D11 swapchain requires Windows + the 'd3d11' feature".into(),
            });
            -1
        }
    })
}

/// Present an acquired D3D11 frame to the attached window (Pixel-2 tail).
///
/// Blits the frame's decoder texture (array slice from the frame) to the
/// attached swapchain backbuffer via the cached video converter, then
/// `Present(1)` (vsync). Single shared device, no fences (mpv ordering,
/// `video/out/d3d11/context.c:233-293`; docs/22 §2).
///
/// The frame is **borrowed, not consumed**: it must still be returned via
/// `engine_release_frame` exactly once. Safe to call at most once per
/// acquire (a second present of the same frame re-presents the same
/// texture — harmless, not an error).
///
/// Returns 0 on success, negative on error: `-100` on null ctx / null
/// frame, `-1` on failure with a diagnostic via `engine_last_error` (no
/// attached window, non-D3D11 frame, converter or `Present` failure).
///
/// # Safety
///
/// Follows the `engine_acquire_frame` / `engine_release_frame` contract:
/// `frame` must be live (acquired, not yet released).
#[no_mangle]
pub unsafe extern "C" fn engine_d3d11_present_frame(
    ctx: *mut EngineCtx,
    frame: *const EngineFrame,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -100;
        };
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return -100;
        };
        #[cfg(all(target_os = "windows", feature = "d3d11"))]
        {
            return ctx.present_d3d11_frame_internal(frame);
        }
        #[cfg(not(all(target_os = "windows", feature = "d3d11")))]
        {
            let _ = frame;
            ctx.set_error(&EngineError::GpuError {
                backend: "d3d".into(),
                msg: "D3D11 present requires Windows + the 'd3d11' feature".into(),
            });
            -1
        }
    })
}
