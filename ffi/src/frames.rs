use std::os::raw::{c_double, c_int, c_void};

use crate::context::EngineCtx;
use crate::frame::{EngineFrame, RecycleHandle};
use crate::support::ffi_guard;

// ── Frame acquisition ────────────────────────────────────────────────────────

/// Acquire the next presentable frame.
///
/// The caller receives a native GPU texture handle via `engine_frame_native_handle`.
/// The frame **must** be returned via `engine_release_frame` before the engine
/// can recycle the backing memory (the texture is freed on the render thread).
///
/// Returns NULL if no frame is ready (non-blocking).
#[no_mangle]
pub unsafe extern "C" fn engine_acquire_frame(ctx: *mut EngineCtx) -> *mut EngineFrame {
    ffi_guard(ctx as *const EngineCtx, std::ptr::null_mut(), || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return std::ptr::null_mut();
        };
        let Some(session) = &ctx.session else {
            return std::ptr::null_mut();
        };
        let Some(out) = session.pop_output() else {
            return std::ptr::null_mut();
        };

        let tx = session.recycle_sender();
        let frame = Box::new(EngineFrame {
            native_handle: out.native_handle,
            width: out.width,
            height: out.height,
            pts_seconds: out.pts_seconds,
            subresource: out.d3d_frame.as_ref().map(|f| f.subresource).unwrap_or(0),
            dxgi_format: out.d3d_frame.as_ref().map(|f| f.dxgi_format).unwrap_or(0),
            color_primaries: out.color.color_primaries,
            color_trc: out.color.color_trc,
            colorspace: out.color.colorspace,
            color_range: out.color.color_range,
            crop_left: out.crop.left,
            crop_top: out.crop.top,
            crop_right: out.crop.right,
            crop_bottom: out.crop.bottom,
            rotation_degrees: out.orientation.rotation_degrees,
            flip_vertical: i32::from(out.orientation.flip_vertical),
            sar_num: out.sar.num,
            sar_den: out.sar.den,
            recycle: RecycleHandle {
                tx,
                frame: Some(out),
            },
        });
        Box::into_raw(frame)
    })
}

/// Return the native GPU texture handle for `frame`.
///
/// The type of the returned pointer matches the backend passed to `engine_create`:
/// * Vulkan  → `VkImage` (u64 non-dispatchable handle cast to pointer)
/// * D3D11   → `ID3D11Texture2D *`
/// * D3D12   → `ID3D12Resource *`
/// * Metal   → `id<MTLTexture>`
///
/// Software-decoded frames (the headless fallback) return a pointer to an
/// engine-owned CPU payload rather than a GPU texture until the CPU→GPU upload
/// path lands.
#[no_mangle]
pub unsafe extern "C" fn engine_frame_native_handle(frame: *const EngineFrame) -> *mut c_void {
    ffi_guard(std::ptr::null(), std::ptr::null_mut(), || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return std::ptr::null_mut();
        };
        frame.native_handle
    })
}

/// Return the presentation timestamp (PTS) of a frame in seconds.
#[no_mangle]
pub unsafe extern "C" fn engine_frame_pts(frame: *const EngineFrame) -> c_double {
    ffi_guard(std::ptr::null(), -1.0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return -1.0;
        };
        frame.pts_seconds
    })
}

/// Return the width of a frame in pixels.
#[no_mangle]
pub unsafe extern "C" fn engine_frame_width(frame: *const EngineFrame) -> u32 {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.width
    })
}

/// Return the height of a frame in pixels.
#[no_mangle]
pub unsafe extern "C" fn engine_frame_height(frame: *const EngineFrame) -> u32 {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.height
    })
}

/// Return the D3D11VA array slice (texture-array index) of a frame.
///
/// Non-D3D11 frames report 0. Null-safe (returns 0), like the other frame
/// getters.
#[no_mangle]
pub unsafe extern "C" fn engine_frame_subresource(frame: *const EngineFrame) -> u32 {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.subresource
    })
}

/// Return the `DXGI_FORMAT` of a frame (read from `GetDesc` at import).
///
/// Non-D3D11 frames report 0. Null-safe (returns 0), same contract as
/// [`engine_frame_subresource`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_dxgi_format(frame: *const EngineFrame) -> u32 {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.dxgi_format
    })
}

/// Return the colour primaries of a frame (`AVCOL_PRI_*` from the bitstream).
///
/// Rendered Vulkan output carries its source's colour. `AVCOL_PRI_UNSPECIFIED`
/// (2) when the bitstream named no value. Null-safe (returns 0), same
/// contract as [`engine_frame_subresource`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_color_primaries(frame: *const EngineFrame) -> c_int {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.color_primaries
    })
}

/// Return the transfer characteristic of a frame (`AVCOL_TRC_*`).
///
/// Same source and null contract as [`engine_frame_color_primaries`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_color_trc(frame: *const EngineFrame) -> c_int {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.color_trc
    })
}

/// Return the YCbCr matrix coefficients of a frame (`AVCOL_SPC_*`).
///
/// Same source and null contract as [`engine_frame_color_primaries`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_color_space(frame: *const EngineFrame) -> c_int {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.colorspace
    })
}

/// Return the luma/chroma range of a frame (`AVCOL_RANGE_*`).
///
/// Same source and null contract as [`engine_frame_color_primaries`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_color_range(frame: *const EngineFrame) -> c_int {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.color_range
    })
}

/// Return the left crop inset of a frame in pixels (`AVFrame.crop_left`).
///
/// Zero when the full frame is visible. Null-safe (returns 0), same
/// contract as [`engine_frame_color_primaries`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_crop_left(frame: *const EngineFrame) -> u32 {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.crop_left
    })
}

/// Return the top crop inset of a frame in pixels (`AVFrame.crop_top`).
///
/// Same source and null contract as [`engine_frame_crop_left`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_crop_top(frame: *const EngineFrame) -> u32 {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.crop_top
    })
}

/// Return the right crop inset of a frame in pixels (`AVFrame.crop_right`).
///
/// Same source and null contract as [`engine_frame_crop_left`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_crop_right(frame: *const EngineFrame) -> u32 {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.crop_right
    })
}

/// Return the bottom crop inset of a frame in pixels (`AVFrame.crop_bottom`).
///
/// Same source and null contract as [`engine_frame_crop_left`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_crop_bottom(frame: *const EngineFrame) -> u32 {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.crop_bottom
    })
}

/// Return the clockwise display rotation of a frame in degrees (`0..360`,
/// from displaymatrix side data, 0 when absent).
///
/// Null-safe (returns 0), same contract as [`engine_frame_crop_left`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_rotation_degrees(frame: *const EngineFrame) -> c_int {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.rotation_degrees
    })
}

/// Return whether a frame flips vertically on display (negative
/// displaymatrix determinant: 1 flips, 0 presents as decoded).
///
/// Null-safe (returns 0), same contract as [`engine_frame_crop_left`].
#[no_mangle]
pub unsafe extern "C" fn engine_frame_flip_vertical(frame: *const EngineFrame) -> c_int {
    ffi_guard(std::ptr::null(), 0, || {
        let Some(frame) = (unsafe { frame.as_ref() }) else {
            return 0;
        };
        frame.flip_vertical
    })
}

/// Release a frame back to the engine's pool.
///
/// Must be called exactly once for each frame acquired via `engine_acquire_frame`.
/// The frame's GPU resources are freed on the render thread, not on the caller's.
#[no_mangle]
pub unsafe extern "C" fn engine_release_frame(ctx: *mut EngineCtx, frame: *mut EngineFrame) {
    ffi_guard(ctx as *const EngineCtx, (), || {
        if ctx.is_null() || frame.is_null() {
            return;
        }
        // SAFETY: we own the allocation from engine_acquire_frame. Dropping the box
        // sends the backing frame over the recycle channel to the render thread.
        drop(unsafe { Box::from_raw(frame) });
    })
}
