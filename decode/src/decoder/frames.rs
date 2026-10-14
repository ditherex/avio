//! Frame conversion: surface-handle/layout readers (VDPAU, NVDEC),
//! `HwFrame` materialise/readback methods, and the VDPAU download.
//! Split out of `decoder/mod.rs` verbatim.

#[cfg(feature = "ffmpeg")]
use super::AvFrameGuard;
#[cfg(feature = "ffmpeg")]
use crate::hw_frame::{CpuFrame, HwFrame, HwSurfaceHandle, NvdecFrameLayout};
#[cfg(feature = "ffmpeg")]
use crate::DecodeError;
#[cfg(all(test, feature = "ffmpeg"))]
use std::sync::Arc;
// Test-only: the lavfi materialise tests open a live decoder.
#[cfg(all(test, feature = "ffmpeg"))]
use super::VideoDecoder;
#[cfg(all(test, feature = "ffmpeg"))]
use crate::HwAccelKind;

// ── VDPAU handle reader (Linux) ───────────────────────────────────────────────
//
// The `Vdpau` handle variant keeps its single-field shape on purpose: the
// remaining decode-owned readback input (the frames-context device chain
// for `av_hwframe_transfer_data`) is read at download time by
// [`vdpau_transfer_to_cpu`], not stored. A null `data[3]` slot fails closed
// here. It never falls through to the software arm (that would misread a
// surface id as CPU planes).

/// Read the `VdpVideoSurface` id out of a live VDPAU `AVFrame`.
///
/// `data[3]` carries the surface (`libavutil/pixfmt.h:194`). The
/// `AvFrameGuard` clone on the owning `HwFrame` keeps the `AVFrame` alive,
/// so the surface outlives the handle. Off Linux there is no `Vdpau` handle
/// variant and no consumer (VDPAU is an X11/Linux-only stack; the only
/// upstream mapper is the GL-gated `vdpau-gl` driver which the verdict keeps
/// OUT — docs/04-decisions.md 2026-10-13 VDPAU entry), so the format fails
/// closed there too.
#[cfg(feature = "ffmpeg")]
pub(crate) fn vdpau_handle_from_frame(
    frame: &ffmpeg_sys_next::AVFrame,
) -> Result<HwSurfaceHandle, DecodeError> {
    #[cfg(target_os = "linux")]
    {
        if frame.data[3].is_null() {
            return Err(DecodeError::SurfaceExtract(
                "VDPAU frame with null surface id (data[3])".into(),
            ));
        }
        Ok(HwSurfaceHandle::Vdpau {
            surface: frame.data[3] as usize as u32,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = frame;
        Err(DecodeError::SurfaceExtract(
            "VDPAU frame on a non-Linux build without a readback consumer \
             (VDPAU is X11/Linux-only; the zero-copy GL mapper stays OUT \
             per the 2026-10-13 VDPAU verdict)"
                .into(),
        ))
    }
}

// ── NVDEC handle + layout readers (Linux/CUDA) ──────────────────────────────
//
// The `Nvdec` handle variant keeps its single-field shape on purpose:
// `interop/src/linux_nvdec_vulkan.rs` destructures `Nvdec { cu_device_ptr }`
// exactly, and that file is owned by a sibling arm. The remaining
// decode-owned readback inputs travel in `NvdecFrameLayout` instead, with
// the same field names the interop `NvdecReadbackLayout` documents.

/// Prefix of FFmpeg's `AVCUDADeviceContext`
/// (`libavutil/hwcontext_cuda.h`: `cuda_ctx`, `stream`, `internal`).
///
/// `ffmpeg-sys-next` binds no CUDA hwcontext struct, so only the first
/// field is named here. Same prefix-declaration pattern as the D3D11VA
/// structs in `hw_accel.rs`. Never constructed in Rust. It aliases
/// FFmpeg-owned device memory.
#[cfg(feature = "ffmpeg")]
#[repr(C)]
struct AvCudaDeviceContextPrefix {
    /// `CUcontext` handle FFmpeg decodes with.
    cuda_ctx: *mut std::ffi::c_void,
}

/// Build the `Nvdec` handle from a live CUDA `AVFrame`.
///
/// Reads the luma `CUdeviceptr` from `data[0]`. A null pointer fails
/// closed. It never guesses a pointer value.
#[cfg(target_os = "linux")]
#[cfg(feature = "ffmpeg")]
pub(crate) fn nvdec_handle_from_frame(
    frame: &ffmpeg_sys_next::AVFrame,
) -> Result<HwSurfaceHandle, DecodeError> {
    if frame.data[0].is_null() {
        return Err(DecodeError::SurfaceExtract(
            "CUDA frame with null luma device pointer (data[0])".into(),
        ));
    }
    Ok(HwSurfaceHandle::Nvdec {
        cu_device_ptr: frame.data[0] as usize as u64,
    })
}

/// Build the decode-owned NVDEC readback layout from a live CUDA `AVFrame`.
///
/// Reads the chroma `CUdeviceptr` (`data[1]`), the device pitches
/// (`linesize[0..2]`), the plane format, and the decode CUDA context. Null
/// plane pointers and non-positive pitches fail closed. Width/pitch
/// coherence stays with the readback planner, which owns the format gate.
/// The context and plane format come from the frame's `hw_frames_ctx`
/// chain when reachable; else the layout reports no context and the frame
/// format. A missing context refuses the copy downstream. It never blocks
/// the layout build.
#[cfg(feature = "ffmpeg")]
pub(crate) fn nvdec_layout_from_frame(
    frame: &ffmpeg_sys_next::AVFrame,
) -> Result<NvdecFrameLayout, DecodeError> {
    if frame.data[1].is_null() {
        return Err(DecodeError::SurfaceExtract(
            "CUDA frame with null chroma device pointer (data[1])".into(),
        ));
    }
    let mut src_pitches = [0usize; 2];
    for plane in 0..2 {
        let linesize = frame.linesize[plane];
        if linesize <= 0 {
            return Err(DecodeError::SurfaceExtract(format!(
                "CUDA frame reports invalid linesize {linesize} on plane {plane}"
            )));
        }
        src_pitches[plane] = linesize as usize;
    }
    let (pix_fmt, cuda_context) = nvdec_ctx_and_sw_format(frame);
    Ok(NvdecFrameLayout {
        pix_fmt,
        chroma_device_ptr: frame.data[1] as usize as u64,
        src_pitches,
        cuda_context,
    })
}

/// Read the plane format and decode CUDA context through the frame's
/// `hw_frames_ctx` chain.
///
/// Chain: `AVFrame.hw_frames_ctx` → `AVHWFramesContext` (`sw_format`,
/// `device_ctx`) → `AVHWDeviceContext.hwctx` → `AVCUDADeviceContext`
/// (`cuda_ctx` first field). Every link is null-checked. Unreachable links
/// yield the frame format and no context. They never trap.
#[cfg(feature = "ffmpeg")]
fn nvdec_ctx_and_sw_format(frame: &ffmpeg_sys_next::AVFrame) -> (i32, Option<u64>) {
    // SAFETY: every pointer is null-checked before dereference. The caller
    // guarantees the frame (and its referenced frames context) outlives
    // the call. Only reads occur. No writes occur.
    unsafe {
        let frames_ref = frame.hw_frames_ctx;
        if frames_ref.is_null() {
            return (frame.format, None);
        }
        let fctx = (*frames_ref).data as *mut ffmpeg_sys_next::AVHWFramesContext;
        if fctx.is_null() {
            return (frame.format, None);
        }
        // `fctx` aliases FFmpeg-owned frames-context memory. `sw_format`
        // is a plain enum field. Reading it cannot trap.
        let sw_format = (*fctx).sw_format as i32;
        let pix_fmt = if sw_format >= 0 {
            sw_format
        } else {
            frame.format
        };
        let dev = (*fctx).device_ctx;
        if dev.is_null() {
            return (pix_fmt, None);
        }
        let hwctx = (*dev).hwctx as *mut AvCudaDeviceContextPrefix;
        if hwctx.is_null() {
            return (pix_fmt, None);
        }
        let ctx = (*hwctx).cuda_ctx;
        if ctx.is_null() {
            return (pix_fmt, None);
        }
        (pix_fmt, Some(ctx as usize as u64))
    }
}

// ── Tier-2 materialise: HwFrame::Software → CpuFrame ──────────────────────────
//
// (Tier-1 design, §5 + §11 step 1.) The `Software` handle above carries only
// dimensions + format; the `AVFrame` bytes stay behind the decode crate wall,
// kept alive by `_drop_guard`. This method materialises an owned `CpuFrame`
// from the live `AVFrame` (data + linesize + format) while the drop guard is
// still attached, so the copy is always lifetime-safe: the guard (an
// `AvFrameGuard` holding a cloned `AVFrame`) lives in the same `HwFrame` and
// cannot drop before `&self` ends.
//
// Lazily copying here (rather than eagerly in `extract_frame`) avoids a
// per-frame memcpy for software frames that are never uploaded. HW-surface
// handles are rejected: their bytes come from the per-row Tier-1 readback
// arms (sibling steps), never from this path.

#[cfg(feature = "ffmpeg")]
impl HwFrame {
    /// Materialise an owned [`CpuFrame`] from a software-decoded frame.
    ///
    /// Copies the NV12/P010 planes (with their native strides) out of the
    /// live `AVFrame` behind `_drop_guard`; colour metadata and PTS are
    /// cloned through unchanged. Returns `DecodeError::SurfaceExtract` for
    /// HW-surface handles and for software formats outside NV12/P010.
    pub fn to_cpu_frame(&self) -> Result<CpuFrame, DecodeError> {
        use crate::hw_frame::copy_cpu_planes;

        let (width, height, _pix_fmt) = match &self.handle {
            HwSurfaceHandle::Software {
                width,
                height,
                pix_fmt,
            } => (*width, *height, *pix_fmt),
            _ => {
                return Err(DecodeError::SurfaceExtract(
                    "to_cpu_frame supports HwSurfaceHandle::Software only \
                     (HW surfaces use the per-row Tier-1 readback arms)"
                        .into(),
                ));
            }
        };

        let guard = self._drop_guard.as_ref().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame has no live AVFrame drop guard".into())
        })?;
        let av_guard = guard.downcast_ref::<AvFrameGuard>().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame drop guard is not a live AVFrame".into())
        })?;
        // SAFETY: `AvFrameGuard::frame` is a valid `av_frame_clone` output
        // owned by the guard, which outlives this call (`&self` borrow).
        let av_frame = unsafe { &*av_guard.frame };
        debug_assert_eq!(av_frame.width as u32, width);
        debug_assert_eq!(av_frame.height as u32, height);

        let (planes, strides) = copy_cpu_planes(av_frame)?;
        CpuFrame::new(
            width,
            height,
            av_frame.format,
            planes,
            strides,
            self.color_metadata.clone(),
            self.pts_us,
        )
    }

    /// Materialise an owned [`CpuFrame`] from a software-decoded frame,
    /// accepting planar YUV420P via an NV12 repack (Tier-2 retry entry).
    ///
    /// Tier-2 MPEG-4 arm (docs/38 item 1): MPEG-4 software-decodes to planar
    /// YUV420P, which [`to_cpu_frame`][HwFrame#method.to_cpu_frame] rejects
    /// (NV12/P010 gate), so the Tier-2 D3D11 upload arm fell to passthrough
    /// with no video. This entry accepts exactly one more input — YUV420P —
    /// repacked to NV12 through
    /// [`copy_yuv420p_planes_as_nv12`][crate::hw_frame::copy_yuv420p_planes_as_nv12]
    /// (scalar inverse of the ported `split_semiplanar` kernel,
    /// `decode/tests/mpv_repack.rs`) into compact strides, with colour
    /// metadata and PTS cloned through unchanged. Every other input
    /// delegates to [`to_cpu_frame`][HwFrame#method.to_cpu_frame] verbatim,
    /// so NV12/P010 bytes and all rejects (non-software handles, missing
    /// guard, unsupported formats, bad dimensions) are identical to today —
    /// no behaviour change for already-working inputs.
    pub fn cpu_frame_from_software(&self) -> Result<CpuFrame, DecodeError> {
        use crate::hw_frame::copy_yuv420p_planes_as_nv12;

        let (width, height, _) = match &self.handle {
            HwSurfaceHandle::Software {
                width,
                height,
                pix_fmt,
            } => (*width, *height, *pix_fmt),
            _ => {
                return Err(DecodeError::SurfaceExtract(
                    "to_cpu_frame supports HwSurfaceHandle::Software only \
                     (HW surfaces use the per-row Tier-1 readback arms)"
                        .into(),
                ));
            }
        };

        let guard = self._drop_guard.as_ref().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame has no live AVFrame drop guard".into())
        })?;
        let av_guard = guard.downcast_ref::<AvFrameGuard>().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame drop guard is not a live AVFrame".into())
        })?;
        // SAFETY: `AvFrameGuard::frame` is a valid `av_frame_clone` output
        // owned by the guard, which outlives this call (`&self` borrow) —
        // the same borrow `to_cpu_frame` takes.
        let av_frame = unsafe { &*av_guard.frame };
        if av_frame.format != CpuFrame::PIX_FMT_YUV420P {
            // NV12/P010 bytes and every other reject path: verbatim
            // delegation, so bytes and error strings match `to_cpu_frame`.
            return self.to_cpu_frame();
        }
        debug_assert_eq!(av_frame.width as u32, width);
        debug_assert_eq!(av_frame.height as u32, height);

        let (planes, strides) = copy_yuv420p_planes_as_nv12(av_frame)?;
        CpuFrame::new(
            width,
            height,
            CpuFrame::PIX_FMT_NV12,
            planes,
            strides,
            self.color_metadata.clone(),
            self.pts_us,
        )
    }

    /// Build the decode-owned NVDEC readback layout for this frame.
    ///
    /// Reads the chroma device pointer, device pitches, plane format, and
    /// decode CUDA context out of the live `AVFrame` behind `_drop_guard`
    /// (see [`nvdec_layout_from_frame`]). The caller maps the result field
    /// by field onto the interop row's `NvdecReadbackLayout`
    /// (`interop/src/linux_nvdec_vulkan.rs`). Returns
    /// `DecodeError::SurfaceExtract` for non-`Nvdec` handles, for a missing
    /// guard, and for null planes or bad pitches.
    // Linux-only arm. `HwSurfaceHandle::Nvdec` is `#[cfg(target_os = "linux")]`
    // in hw_frame.rs, so this method needs the same axis. Gating only on
    // `feature = "ffmpeg"` broke `cargo check -p engine-decode --features ffmpeg`
    // on Windows (check 3 of scripts/windows/verify.ps1) with
    // "no variant named `Nvdec`". Platform and feature are separate gates.
    #[cfg(target_os = "linux")]
    pub fn nvdec_layout(&self) -> Result<NvdecFrameLayout, DecodeError> {
        let HwSurfaceHandle::Nvdec { .. } = &self.handle else {
            return Err(DecodeError::SurfaceExtract(
                "nvdec_layout supports HwSurfaceHandle::Nvdec only \
                 (HW surfaces use the per-row Tier-1 readback arms)"
                    .into(),
            ));
        };

        let guard = self._drop_guard.as_ref().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame has no live AVFrame drop guard".into())
        })?;
        let av_guard = guard.downcast_ref::<AvFrameGuard>().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame drop guard is not a live AVFrame".into())
        })?;
        // SAFETY: `AvFrameGuard::frame` is a valid `av_frame_clone` output
        // owned by the guard, which outlives this call (`&self` borrow).
        let av_frame = unsafe { &*av_guard.frame };
        nvdec_layout_from_frame(av_frame)
    }

    /// Download this frame's `VdpVideoSurface` to an owned [`CpuFrame`]
    /// (VDPAU readback-first arm, Tier 1).
    ///
    /// Runs the generic `av_hwframe_transfer_data` download against the live
    /// `AVFrame` behind `_drop_guard` (see [`vdpau_transfer_to_cpu`]), then
    /// converges on the shared carrier: colour metadata and PTS are cloned
    /// through unchanged, and the byte layout obeys the same `CpuFrame`
    /// contract the shared `render_software_upload` tail consumes. Returns
    /// `DecodeError::SurfaceExtract` for non-`Vdpau` handles, for a missing
    /// guard, and for every transfer failure (no VDPAU hardware here means
    /// every live-surface call fails closed — never faked green).
    // Linux-only arm, same reason as `nvdec_layout` above.
    #[cfg(target_os = "linux")]
    pub fn vdpau_readback(&self) -> Result<CpuFrame, DecodeError> {
        let HwSurfaceHandle::Vdpau { .. } = &self.handle else {
            return Err(DecodeError::SurfaceExtract(
                "vdpau_readback supports HwSurfaceHandle::Vdpau only \
                 (software frames use to_cpu_frame; other HW surfaces use \
                 their own per-row Tier-1 readback arms)"
                    .into(),
            ));
        };

        let guard = self._drop_guard.as_ref().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame has no live AVFrame drop guard".into())
        })?;
        let av_guard = guard.downcast_ref::<AvFrameGuard>().ok_or_else(|| {
            DecodeError::SurfaceExtract("HwFrame drop guard is not a live AVFrame".into())
        })?;
        // SAFETY: `AvFrameGuard::frame` is a valid `av_frame_clone` output
        // owned by the guard, which outlives this call (`&self` borrow).
        // This is the same lifetime constraint the VAAPI row documents:
        // the live frame stays behind the guard and decode is read-only
        // for this arm — the returned `Vec`s are independent copies.
        let av_frame = unsafe { &*av_guard.frame };
        let (pix_fmt, planes, strides) = vdpau_transfer_to_cpu(av_frame)?;
        CpuFrame::new(
            av_frame.width as u32,
            av_frame.height as u32,
            pix_fmt,
            planes,
            strides,
            self.color_metadata.clone(),
            self.pts_us,
        )
    }
}

// ── Tier-1 download: VDPAU surface → CPU planes ──────────────────────────────
//
// (VDPAU readback-first arm, docs/04-decisions.md 2026-10-13 VDPAU entry.)
// Bytes leave the `VdpVideoSurface` through FFmpeg's generic HW→SW download
// `av_hwframe_transfer_data` (`libavutil/hwcontext.h:401`): allocate a
// destination `AVFrame` in a transfer-listed software format (NV12
// preferred, P010 second — the v1 `CpuFrame` gate), run the transfer with
// `flags = 0`, then copy the planes out with the existing
// `copy_cpu_planes` helper so the bytes converge on `CpuFrame` and the
// shared `render_software_upload` tail. No upload code is built here.
//
// `VdpVideoSurfaceGetBitsYCbCr` is the documented box-gated alternative:
// it needs the libvdpau link (a new system dependency this crate must not
// add — and `ldconfig` shows no libvdpau on this box), so it is recorded,
// never called. The generic transfer needs no VDPAU or X11 headers: only
// libavutil enums plus the two transfer functions, all bound by
// `ffmpeg-sys-next`.
//
// Lifetime: `src` is borrowed; the caller (`HwFrame::vdpau_readback`) holds
// the `AvFrameGuard` across the call, so the surface (and its frames
// context) outlives the transfer. The returned `Vec`s are independent
// copies. Every failure is `DecodeError::SurfaceExtract` with the FFmpeg
// return code or the missing link named.

/// Download a live VDPAU `AVFrame` to owned CPU planes.
///
/// Returns `(pix_fmt, planes, strides)` for the transfer-picked software
/// format; the caller builds the `CpuFrame` (supplying colour + PTS).
#[cfg(feature = "ffmpeg")]
pub(crate) fn vdpau_transfer_to_cpu(
    src: &ffmpeg_sys_next::AVFrame,
) -> Result<(i32, [Vec<u8>; 2], [usize; 2]), DecodeError> {
    use ffmpeg_sys_next::*;

    if src.format != AVPixelFormat::AV_PIX_FMT_VDPAU as i32 {
        return Err(DecodeError::SurfaceExtract(format!(
            "vdpau_transfer_to_cpu needs AV_PIX_FMT_VDPAU, got format {}",
            src.format,
        )));
    }
    if src.data[3].is_null() {
        return Err(DecodeError::SurfaceExtract(
            "VDPAU download with null surface id (data[3])".into(),
        ));
    }
    if src.width <= 0 || src.height <= 0 {
        return Err(DecodeError::SurfaceExtract(format!(
            "VDPAU download with invalid dimensions {}x{}",
            src.width, src.height,
        )));
    }
    if src.hw_frames_ctx.is_null() {
        // Without the frames context there is no device chain for the
        // backend to download through. Fail closed before any FFmpeg call.
        return Err(DecodeError::SurfaceExtract(
            "VDPAU download with no hw_frames_ctx (device chain unreachable)".into(),
        ));
    }

    // SAFETY: every pointer below is null-checked before dereference; `src`
    // (and its referenced frames context) outlives this call by the
    // caller's guard. `dst` is owned by us and freed on every path.
    unsafe {
        // Pick the download format from the backend's transfer list
        // (`hwcontext.h:417-430`): NV12 first, P010 second (v1 CpuFrame
        // gate). Anything else fails closed as UnsupportedFormat.
        let mut formats: *mut AVPixelFormat = std::ptr::null_mut();
        let list_ret = av_hwframe_transfer_get_formats(
            src.hw_frames_ctx,
            AVHWFrameTransferDirection::AV_HWFRAME_TRANSFER_DIRECTION_FROM,
            &mut formats,
            0,
        );
        if list_ret < 0 || formats.is_null() {
            return Err(DecodeError::SurfaceExtract(format!(
                "av_hwframe_transfer_get_formats(VDPAU) failed (ret={list_ret})"
            )));
        }
        let mut picked: Option<AVPixelFormat> = None;
        let mut p = formats;
        while *p != AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == AVPixelFormat::AV_PIX_FMT_NV12 && picked.is_none() {
                picked = Some(*p);
                break; // NV12 preferred: stop at first sight.
            }
            if *p == AVPixelFormat::AV_PIX_FMT_P010LE && picked.is_none() {
                picked = Some(*p); // Keep scanning: NV12 may come later.
            }
            p = p.add(1);
        }
        av_free(formats as *mut std::ffi::c_void);
        let dst_fmt = picked.ok_or_else(|| {
            DecodeError::SurfaceExtract(
                "VDPAU transfer lists no NV12/P010 download format (v1 CpuFrame gate)".into(),
            )
        })?;

        let dst = av_frame_alloc();
        if dst.is_null() {
            return Err(DecodeError::SurfaceExtract(
                "av_frame_alloc failed for VDPAU download destination (OOM)".into(),
            ));
        }
        // From here every failure path frees `dst`.
        let result: Result<(i32, [Vec<u8>; 2], [usize; 2]), DecodeError> = (|| {
            (*dst).format = dst_fmt as i32;
            (*dst).width = src.width;
            (*dst).height = src.height;
            let ret = av_hwframe_transfer_data(dst, src as *const AVFrame, 0);
            if ret < 0 {
                return Err(DecodeError::SurfaceExtract(format!(
                    "av_hwframe_transfer_data(VDPAU→{}) failed (ret={ret})",
                    dst_fmt as i32,
                )));
            }
            let (planes, strides) = crate::hw_frame::copy_cpu_planes(&*dst)?;
            Ok((dst_fmt as i32, planes, strides))
        })();
        av_frame_free(&mut (dst as *mut AVFrame));
        result
    }
}

// ── Tier-2 materialise tests (§10.3 + synthetic-AVFrame copy tests) ───────────

/// All tests in this module need the `ffmpeg` feature (live `AVFrame`s).
#[cfg(all(test, feature = "ffmpeg"))]
mod cpu_frame_materialise_tests {
    use super::*;
    use crate::hw_frame::ColorMetadata;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    /// Allocate a writable software `AVFrame` of `pix_fmt`/`w`/`h` and fill
    /// both planes with position-dependent bytes.
    ///
    /// Returns an owned frame pointer; the caller must wrap it in an
    /// `AvFrameGuard` (which frees it).
    unsafe fn synthetic_av_frame(
        pix_fmt: ffmpeg_sys_next::AVPixelFormat,
        w: i32,
        h: i32,
        bpp: usize,
    ) -> *mut ffmpeg_sys_next::AVFrame {
        use ffmpeg_sys_next::*;
        // SAFETY: fresh `av_frame_alloc` output; all pointer ops below stay
        // within the `av_frame_get_buffer` allocation (`linesize * rows`).
        unsafe {
            let f = av_frame_alloc();
            assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
            (*f).format = pix_fmt as i32;
            (*f).width = w;
            (*f).height = h;
            assert_eq!(av_frame_get_buffer(f, 0), 0, "av_frame_get_buffer failed");
            // av_frame_get_buffer guarantees writable data pointers.
            assert_eq!(av_frame_make_writable(f), 0);
            let row_bytes = w as usize * bpp;
            for plane in 0..2 {
                let rows = if plane == 0 { h } else { h / 2 } as usize;
                let stride = (*f).linesize[plane] as usize;
                assert!(stride >= row_bytes, "unexpected linesize {stride}");
                for y in 0..rows {
                    let dst = (*f).data[plane].add(y * stride);
                    for x in 0..row_bytes {
                        // Readable pattern: (linear index * 7 + 1) % 256.
                        *dst.add(x) = (((y * stride + x) * 7 + 1) % 256) as u8;
                    }
                }
            }
            f
        }
    }

    /// Wrap a raw frame pointer the way `extract_frame` does and materialise.
    fn materialise_from_raw(
        frame: *mut ffmpeg_sys_next::AVFrame,
        pix_fmt: i32,
        w: u32,
        h: u32,
    ) -> Result<CpuFrame, DecodeError> {
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: w,
                height: h,
                pix_fmt,
            },
            1000,
            0,
            w,
            h,
            0,
            ColorMetadata::default(),
        )
        .with_drop_guard(Arc::new(AvFrameGuard { frame }));
        hw.to_cpu_frame()
    }

    #[test]
    fn materialise_nv12_from_synthetic_avframe() {
        use ffmpeg_sys_next::AVPixelFormat;
        let w = 64u32;
        let h = 48u32;
        // SAFETY: `frame` is immediately moved into an `AvFrameGuard`.
        let frame =
            unsafe { synthetic_av_frame(AVPixelFormat::AV_PIX_FMT_NV12, w as i32, h as i32, 1) };
        let cpu =
            materialise_from_raw(frame, CpuFrame::PIX_FMT_NV12, w, h).expect("NV12 materialise");
        assert_eq!((cpu.width, cpu.height), (w, h));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.pts_us, 1000);
        assert!(cpu.strides[0] >= w as usize);
        assert_eq!(cpu.planes[0].len(), cpu.strides[0] * h as usize);
        assert_eq!(cpu.planes[1].len(), cpu.strides[1] * h as usize / 2);
        // Spot-check copied content against the fill pattern (stride-aware).
        for (y, plane_rows) in [(0u32, h), (h - 1, h), (0, h / 2)] {
            let plane = if plane_rows == h { 0 } else { 1 };
            let row = cpu.row(plane, y).expect("row in range");
            assert_eq!(row.len(), w as usize);
            let stride = cpu.strides[plane];
            for (x, b) in row.iter().enumerate() {
                assert_eq!(*b, (((y as usize * stride + x) * 7 + 1) % 256) as u8);
            }
        }
    }

    #[test]
    fn materialise_p010_from_synthetic_avframe() {
        use ffmpeg_sys_next::AVPixelFormat;
        let w = 64u32;
        let h = 48u32;
        // SAFETY: `frame` is immediately moved into an `AvFrameGuard`.
        let frame =
            unsafe { synthetic_av_frame(AVPixelFormat::AV_PIX_FMT_P010LE, w as i32, h as i32, 2) };
        let cpu =
            materialise_from_raw(frame, CpuFrame::PIX_FMT_P010, w, h).expect("P010 materialise");
        assert_eq!((cpu.width, cpu.height), (w, h));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_P010);
        let row = cpu.row(0, 0).expect("luma row 0");
        assert_eq!(row.len(), w as usize * 2);
        let stride = cpu.strides[0];
        for (x, b) in row.iter().enumerate() {
            assert_eq!(*b, ((x * 7 + 1) % 256) as u8, "stride={stride}");
        }
    }

    /// Allocate a writable planar YUV420P `AVFrame` and fill all three planes
    /// with distinguishable position-dependent bytes (luma `(i*7+1)`, U
    /// `(i*5+2)`, V `(i*3+4)`, stride-aware like `synthetic_av_frame`).
    ///
    /// Returns an owned frame pointer; the caller must wrap it in an
    /// `AvFrameGuard` (which frees it).
    unsafe fn synthetic_yuv420p_frame(
        w: i32,
        h: i32,
    ) -> *mut ffmpeg_sys_next::AVFrame {
        use ffmpeg_sys_next::*;
        // SAFETY: fresh `av_frame_alloc` output; all pointer ops below stay
        // within the `av_frame_get_buffer` allocation (`linesize * rows`).
        unsafe {
            let f = av_frame_alloc();
            assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
            (*f).format = AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
            (*f).width = w;
            (*f).height = h;
            assert_eq!(av_frame_get_buffer(f, 0), 0, "av_frame_get_buffer failed");
            assert_eq!(av_frame_make_writable(f), 0);
            let strides = [
                (*f).linesize[0] as usize,
                (*f).linesize[1] as usize,
                (*f).linesize[2] as usize,
            ];
            for y in 0..h as usize {
                let dst = (*f).data[0].add(y * strides[0]);
                for x in 0..w as usize {
                    *dst.add(x) = (((y * strides[0] + x) * 7 + 1) % 256) as u8;
                }
            }
            for y in 0..h as usize / 2 {
                for (plane, mult, add) in [(1usize, 5usize, 2usize), (2, 3, 4)] {
                    let dst = (*f).data[plane].add(y * strides[plane]);
                    for x in 0..w as usize / 2 {
                        *dst.add(x) = (((y * strides[plane] + x) * mult + add) % 256) as u8;
                    }
                }
            }
            f
        }
    }

    /// Snapshot the source YUV420P content rows as the NV12 expectation:
    /// luma verbatim, chroma interleaved U,V per pair (the `CpuFrame` §5
    /// layout the repack must produce byte-exactly).
    ///
    /// SAFETY: `f` must be a live writable YUV420P `AVFrame` with `w`×`h`
    /// dimensions; reads `linesize * rows` bytes per plane.
    unsafe fn expect_nv12_from_yuv420p(
        f: *mut ffmpeg_sys_next::AVFrame,
        w: usize,
        h: usize,
    ) -> [Vec<u8>; 2] {
        unsafe {
            let f = &*f;
            let (ys, us, vs) = (
                f.linesize[0] as usize,
                f.linesize[1] as usize,
                f.linesize[2] as usize,
            );
            let mut luma = Vec::with_capacity(w * h);
            for y in 0..h {
                luma.extend_from_slice(std::slice::from_raw_parts(
                    f.data[0].add(y * ys),
                    w,
                ));
            }
            let mut chroma = Vec::with_capacity(w * h / 2);
            for y in 0..h / 2 {
                let urow =
                    std::slice::from_raw_parts(f.data[1].add(y * us), w / 2);
                let vrow =
                    std::slice::from_raw_parts(f.data[2].add(y * vs), w / 2);
                for (u, v) in urow.iter().zip(vrow.iter()) {
                    chroma.push(*u);
                    chroma.push(*v);
                }
            }
            [luma, chroma]
        }
    }

    /// Wrap a raw frame pointer the way `extract_frame` does and materialise
    /// through the Tier-2 retry entry.
    fn materialise_retry_from_raw(
        frame: *mut ffmpeg_sys_next::AVFrame,
        pix_fmt: i32,
        w: u32,
        h: u32,
    ) -> Result<CpuFrame, DecodeError> {
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: w,
                height: h,
                pix_fmt,
            },
            2000,
            0,
            w,
            h,
            0,
            ColorMetadata::default(),
        )
        .with_drop_guard(Arc::new(AvFrameGuard { frame }));
        hw.cpu_frame_from_software()
    }

    /// Dispatch contract for the Tier-2 D3D11 retry (`render_software`): a
    /// YUV420P software frame — what MPEG-4 SW decode vends — is rejected by
    /// `to_cpu_frame` (the docs/38 item-1 gap) and accepted by
    /// `cpu_frame_from_software` as byte-exact NV12 with compact strides and
    /// cloned PTS. This is the exact condition the playback retry keys on
    /// (`to_cpu_frame` Err → retry → upload instead of passthrough).
    #[test]
    fn yuv420p_retry_engages_where_to_cpu_frame_fails() {
        use ffmpeg_sys_next::AVPixelFormat;
        let w = 64u32;
        let h = 48u32;
        // SAFETY: `frame` is snapshotted then immediately moved into an
        // `AvFrameGuard`.
        let frame = unsafe { synthetic_yuv420p_frame(w as i32, h as i32) };
        let expected = unsafe { expect_nv12_from_yuv420p(frame, w as usize, h as usize) };
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: w,
                height: h,
                pix_fmt: AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            },
            2000,
            0,
            w,
            h,
            0,
            ColorMetadata::default(),
        )
        .with_drop_guard(Arc::new(AvFrameGuard { frame }));
        let gap = hw
            .to_cpu_frame()
            .expect_err("YUV420P must fail the NV12/P010 gate");
        assert!(
            gap.to_string().contains("unsupported"),
            "unexpected gap error: {gap}"
        );
        let cpu = hw
            .cpu_frame_from_software()
            .expect("YUV420P repack must succeed");
        assert_eq!((cpu.width, cpu.height), (w, h));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.strides, [w as usize, w as usize]);
        assert_eq!(cpu.planes, expected);
        assert_eq!(cpu.pts_us, 2000);
    }

    /// Odd-dimension YUV420P is rejected by the retry (the NV12 carrier
    /// needs even dims) — a new input class, so a new message, but still
    /// fail-closed, never a truncated plane.
    #[test]
    fn yuv420p_retry_rejects_odd_dimensions() {
        use ffmpeg_sys_next::AVPixelFormat;
        // SAFETY: `frame` is immediately moved into an `AvFrameGuard`.
        let frame = unsafe { synthetic_yuv420p_frame(63, 48) };
        let err = materialise_retry_from_raw(
            frame,
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            63,
            48,
        )
        .expect_err("odd-width YUV420P must be rejected");
        assert!(
            err.to_string().contains("even"),
            "unexpected error: {err}"
        );
    }

    /// No behaviour change for already-working inputs: on NV12 and P010
    /// frames `cpu_frame_from_software` returns carriers identical to
    /// `to_cpu_frame` (format, strides, and every byte).
    #[test]
    fn retry_parity_for_nv12_and_p010() {
        use ffmpeg_sys_next::AVPixelFormat;
        for (fmt, pix_fmt, bpp) in [
            (AVPixelFormat::AV_PIX_FMT_NV12, CpuFrame::PIX_FMT_NV12, 1),
            (
                AVPixelFormat::AV_PIX_FMT_P010LE,
                CpuFrame::PIX_FMT_P010,
                2,
            ),
        ] {
            let w = 64u32;
            let h = 48u32;
            // SAFETY: `frame` is immediately moved into an `AvFrameGuard`.
            let frame = unsafe { synthetic_av_frame(fmt, w as i32, h as i32, bpp) };
            let hw = HwFrame::new(
                HwSurfaceHandle::Software {
                    width: w,
                    height: h,
                    pix_fmt,
                },
                1000,
                0,
                w,
                h,
                0,
                ColorMetadata::default(),
            )
            .with_drop_guard(Arc::new(AvFrameGuard { frame }));
            let direct = hw.to_cpu_frame().expect("NV12/P010 direct path");
            let retry = hw
                .cpu_frame_from_software()
                .expect("NV12/P010 retry path");
            assert_eq!(direct.pix_fmt, retry.pix_fmt);
            assert_eq!(direct.strides, retry.strides);
            assert_eq!(direct.planes, retry.planes);
            assert_eq!(direct.pts_us, retry.pts_us);
        }
    }

    /// Rejection matrix unchanged: every input `to_cpu_frame` rejects,
    /// `cpu_frame_from_software` rejects with the IDENTICAL string (verbatim
    /// delegation) — packed RGB24, single-plane GRAY8, and a guard-less
    /// software frame (no live AVFrame).
    #[test]
    fn rejection_matrix_unchanged_for_other_formats() {
        use ffmpeg_sys_next::*;
        for pix_fmt in [
            AVPixelFormat::AV_PIX_FMT_RGB24 as i32,
            AVPixelFormat::AV_PIX_FMT_GRAY8 as i32,
        ] {
            // SAFETY: freshly allocated frame, immediately moved into an
            // `AvFrameGuard`. No pixel buffer: the format gate rejects
            // before any byte is read.
            let frame = unsafe {
                let f = av_frame_alloc();
                assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
                (*f).format = pix_fmt;
                (*f).width = 64;
                (*f).height = 48;
                f
            };
            let hw = HwFrame::new(
                HwSurfaceHandle::Software {
                    width: 64,
                    height: 48,
                    pix_fmt,
                },
                0,
                0,
                64,
                48,
                0,
                ColorMetadata::default(),
            )
            .with_drop_guard(Arc::new(AvFrameGuard { frame }));
            let direct = hw.to_cpu_frame().expect_err("non-v1 format");
            let retry = hw.cpu_frame_from_software().expect_err("non-v1 format");
            assert_eq!(
                direct.to_string(),
                retry.to_string(),
                "pix_fmt={pix_fmt}: retry must reject identically"
            );
        }
        // Guard-less software frame: identical "no live AVFrame" diagnostic.
        let bare = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 64,
                height: 48,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        assert_eq!(
            bare.to_cpu_frame().expect_err("no guard").to_string(),
            bare.cpu_frame_from_software()
                .expect_err("no guard")
                .to_string(),
        );
    }

    /// `to_cpu_frame` rejects non-software handles (HW bytes belong to the
    /// Tier-1 readback arms, never this path).
    #[cfg(target_os = "linux")]
    #[test]
    fn rejects_hw_handle() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Vaapi {
                surface_id: 0,
                drm_device_fd: -1,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw
            .to_cpu_frame()
            .expect_err("Vaapi handle must be rejected");
        assert!(
            err.to_string().contains("Software"),
            "unexpected error: {err}"
        );
    }

    /// Directory for generated fixtures: workspace `target/` (gitignored,
    /// never committed), namespaced by pid for parallel-test safety.
    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .join(format!("cpuframe_fixtures_{}", std::process::id()))
    }

    /// §10.3: decode a lavfi-generated NV12 fixture through the real software
    /// decoder and materialise a `CpuFrame` from the live `AVFrame`.
    #[test]
    fn extract_from_lavfi_nv12_fixture() {
        use std::process::Command;

        let dir = fixture_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("SKIP: cannot create fixture dir {}: {e}", dir.display());
            return;
        }
        let clip = dir.join("nv12.mkv");
        let gen = Command::new("ffmpeg")
            .args(["-hide_banner", "-y", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1"])
            .args(["-pix_fmt", "nv12", "-c:v", "rawvideo"])
            .arg(&clip)
            .status();
        let status = match gen {
            Err(e) => {
                eprintln!("SKIP: ffmpeg CLI not available: {e}");
                return;
            }
            Ok(s) => s,
        };
        assert!(status.success(), "ffmpeg NV12 fixture encode failed");
        // rawvideo-in-Matroska must demux back as NV12 (verified by hand;
        // P010 does NOT round-trip through containers — covered synthetically).
        let interrupt = Arc::new(AtomicBool::new(false));
        let mut dec = match VideoDecoder::open(
            clip.to_str().unwrap(),
            HwAccelKind::Software,
            None,
            interrupt,
        ) {
            Ok(d) => d,
            Err(e) => {
                let _ = std::fs::remove_file(&clip);
                panic!("software decoder open failed: {e}");
            }
        };
        let mut cpu: Option<CpuFrame> = None;
        while cpu.is_none() {
            match dec.decode_one_frame() {
                Ok(Some(frame)) => {
                    assert_eq!((frame.width, frame.height), (64, 48));
                    match &frame.handle {
                        HwSurfaceHandle::Software { pix_fmt, .. } => {
                            assert_eq!(*pix_fmt, CpuFrame::PIX_FMT_NV12);
                        }
                        _ => panic!("expected Software handle, got {:?}", frame.handle),
                    }
                    cpu = Some(frame.to_cpu_frame().expect("materialise live frame"));
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = std::fs::remove_file(&clip);
                    panic!("decode failed: {e}");
                }
            }
        }
        let _ = std::fs::remove_file(&clip);
        let _ = std::fs::remove_dir(&dir);
        let cpu = cpu.expect("fixture produced no frames");
        assert_eq!((cpu.width, cpu.height), (64, 48));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert!(cpu.strides[0] >= 64);
        assert_eq!(cpu.planes[0].len(), cpu.strides[0] * 48);
        assert_eq!(cpu.planes[1].len(), cpu.strides[1] * 24);
        assert_eq!(cpu.row(0, 0).map(|r| r.len()), Some(64));
        // testsrc output is real picture content, never all-black.
        let luma_sum: u64 = cpu.planes[0].iter().map(|&b| b as u64).sum();
        assert!(luma_sum > 0, "luma plane is unexpectedly all zero");
    }

    /// §10.3 (Tier-2 MPEG-4 arm, docs/38 item 1): a lavfi-generated MPEG-4
    /// fixture software-decodes to planar YUV420P — the exact P1 gap shape.
    /// `to_cpu_frame` must reject it (NV12/P010 gate) while
    /// `cpu_frame_from_software` yields a compact NV12 `CpuFrame` with real
    /// picture content. Skips gracefully without the ffmpeg CLI or the
    /// mpeg4 encoder (same discipline as the NV12 fixture test above).
    #[test]
    fn extract_from_lavfi_mpeg4_yuv420p_fixture() {
        use std::process::Command;

        // Own subdirectory: the NV12 fixture test above shares the pid
        // namespace, and both tests run in parallel — a shared dir races
        // `remove_dir` against the sibling's encode/decode.
        let dir = fixture_dir().join("mpeg4");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("SKIP: cannot create fixture dir {}: {e}", dir.display());
            return;
        }
        let clip = dir.join("yuv420p.mp4");
        let gen = Command::new("ffmpeg")
            .args(["-hide_banner", "-y", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1"])
            .args(["-c:v", "mpeg4", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status();
        let status = match gen {
            Err(e) => {
                eprintln!("SKIP: ffmpeg CLI not available: {e}");
                return;
            }
            Ok(s) => s,
        };
        if !status.success() {
            eprintln!("SKIP: mpeg4 encoder missing");
            return;
        }
        let interrupt = Arc::new(AtomicBool::new(false));
        let mut dec = match VideoDecoder::open(
            clip.to_str().unwrap(),
            HwAccelKind::Software,
            None,
            interrupt,
        ) {
            Ok(d) => d,
            Err(e) => {
                let _ = std::fs::remove_file(&clip);
                panic!("software decoder open failed: {e}");
            }
        };
        let mut cpu: Option<CpuFrame> = None;
        while cpu.is_none() {
            match dec.decode_one_frame() {
                Ok(Some(frame)) => {
                    assert_eq!((frame.width, frame.height), (64, 48));
                    match &frame.handle {
                        HwSurfaceHandle::Software { pix_fmt, .. } => {
                            assert_eq!(
                                *pix_fmt,
                                CpuFrame::PIX_FMT_YUV420P,
                                "MPEG-4 SW decode must vend planar YUV420P"
                            );
                        }
                        _ => panic!("expected Software handle, got {:?}", frame.handle),
                    }
                    // The gap, pinned: the NV12/P010-only entry rejects.
                    let gap = frame
                        .to_cpu_frame()
                        .expect_err("YUV420P must fail the NV12/P010 gate");
                    assert!(
                        gap.to_string().contains("unsupported"),
                        "unexpected gap error: {gap}"
                    );
                    // The fix: the retry entry yields compact NV12.
                    cpu = Some(
                        frame
                            .cpu_frame_from_software()
                            .expect("YUV420P repack must succeed"),
                    );
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = std::fs::remove_file(&clip);
                    panic!("decode failed: {e}");
                }
            }
        }
        let _ = std::fs::remove_file(&clip);
        let _ = std::fs::remove_dir(&dir);
        let cpu = cpu.expect("fixture produced no frames");
        assert_eq!((cpu.width, cpu.height), (64, 48));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.strides, [64, 64]);
        assert_eq!(cpu.planes[0].len(), 64 * 48);
        assert_eq!(cpu.planes[1].len(), 64 * 24);
        let luma_sum: u64 = cpu.planes[0].iter().map(|&b| b as u64).sum();
        assert!(luma_sum > 0, "luma plane is unexpectedly all zero");
    }
}

// ── NVDEC extraction tests (headless slice) ─────────────────────────────────
//
// Real CUDA frames need an NVIDIA driver, so these tests drive the pure
// field readers with synthetic `AVFrame`s. Fake device pointers are only
// ever cast to integers, never dereferenced. The box-gated proof (live
// CUDA frame through extract into interop readback with pixel-compare)
// runs on an NVIDIA box.

/// All tests in this module need the `ffmpeg` feature (live `AVFrame`s).
#[cfg(all(test, feature = "ffmpeg"))]
mod nvdec_extract_tests {
    use super::*;
    use crate::hw_frame::ColorMetadata;

    const LUMA_PTR: u64 = 0x1000;
    const CHROMA_PTR: u64 = 0x2000;

    /// Synthetic CUDA `AVFrame` by value. No buffers are allocated. The
    /// readers only cast `data[i]` to integers, so fake non-null pointers
    /// are safe. `hw_frames_ctx` stays null (no device on this box), so
    /// the layout reports no CUDA context.
    fn synthetic_cuda_frame() -> ffmpeg_sys_next::AVFrame {
        // SAFETY: `zeroed` is valid for a plain-data bindgen struct that
        // is never passed to FFmpeg. Only safe field reads occur below.
        let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
        frame.format = ffmpeg_sys_next::AVPixelFormat::AV_PIX_FMT_CUDA as i32;
        frame.width = 64;
        frame.height = 48;
        frame.data[0] = LUMA_PTR as *mut u8;
        frame.data[1] = CHROMA_PTR as *mut u8;
        frame.linesize[0] = 128;
        frame.linesize[1] = 128;
        frame
    }

    /// The CUDA format value must differ from every software format the
    /// old code could misclassify. `AV_PIX_FMT_CUDA >= 0` once fell into
    /// the software arm. The new arm claims it first.
    #[test]
    fn cuda_format_shadows_no_software_format() {
        use ffmpeg_sys_next::AVPixelFormat;
        let cuda = AVPixelFormat::AV_PIX_FMT_CUDA as i32;
        assert!(cuda >= 0, "CUDA format must be non-negative");
        for sw in [
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            AVPixelFormat::AV_PIX_FMT_NV12 as i32,
            AVPixelFormat::AV_PIX_FMT_P010LE as i32,
        ] {
            assert_ne!(cuda, sw, "CUDA arm must not claim software format {sw}");
        }
    }

    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_builds_luma_ptr() {
        let frame = synthetic_cuda_frame();
        let handle = nvdec_handle_from_frame(&frame).expect("valid CUDA frame");
        match handle {
            HwSurfaceHandle::Nvdec { cu_device_ptr } => {
                assert_eq!(cu_device_ptr, LUMA_PTR);
            }
            _ => panic!("expected Nvdec handle, got {handle:?}"),
        }
    }

    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_rejects_null_luma() {
        let mut frame = synthetic_cuda_frame();
        frame.data[0] = std::ptr::null_mut();
        let err = nvdec_handle_from_frame(&frame).expect_err("null luma must fail");
        assert!(
            err.to_string().contains("data[0]"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn layout_plumbing_on_synthetic_frame() {
        use ffmpeg_sys_next::AVPixelFormat;
        let frame = synthetic_cuda_frame();
        let layout = nvdec_layout_from_frame(&frame).expect("valid CUDA frame");
        assert_eq!(layout.chroma_device_ptr, CHROMA_PTR);
        assert_eq!(layout.src_pitches, [128, 128]);
        // No device chain on this box, so the frame format stands in and
        // no context is reported. The readback planner rejects the
        // non-NV12/P010 format downstream. It never copies blind.
        assert_eq!(layout.pix_fmt, AVPixelFormat::AV_PIX_FMT_CUDA as i32);
        assert_eq!(layout.cuda_context, None);
    }

    #[test]
    fn layout_rejects_null_chroma() {
        let mut frame = synthetic_cuda_frame();
        frame.data[1] = std::ptr::null_mut();
        let err = nvdec_layout_from_frame(&frame).expect_err("null chroma must fail");
        assert!(
            err.to_string().contains("data[1]"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn layout_rejects_bad_linesize() {
        for bad in [0, -32] {
            let mut frame = synthetic_cuda_frame();
            frame.linesize[0] = bad;
            let err = nvdec_layout_from_frame(&frame).expect_err("bad pitch must fail");
            assert!(err.to_string().contains("linesize"), "pitch {bad}: {err}");
        }
    }

    /// The `HwFrame::nvdec_layout` method reads through the live drop
    /// guard exactly as the real path does (clone-backed guard, fake
    /// device pointers, no device chain).
    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn method_reads_layout_through_live_guard() {
        use ffmpeg_sys_next::*;
        // SAFETY: fresh `av_frame_alloc` output. Fields are set directly.
        // Fake `data` pointers are never dereferenced. The guard frees it.
        let raw = unsafe {
            let f = av_frame_alloc();
            assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
            (*f).format = AVPixelFormat::AV_PIX_FMT_CUDA as i32;
            (*f).width = 64;
            (*f).height = 48;
            (*f).data[0] = LUMA_PTR as *mut u8;
            (*f).data[1] = CHROMA_PTR as *mut u8;
            (*f).linesize[0] = 128;
            (*f).linesize[1] = 128;
            f
        };
        let hw = HwFrame::new(
            HwSurfaceHandle::Nvdec {
                cu_device_ptr: LUMA_PTR,
            },
            2000,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        )
        .with_drop_guard(Arc::new(AvFrameGuard { frame: raw }));
        let layout = hw.nvdec_layout().expect("guard-backed layout");
        assert_eq!(layout.chroma_device_ptr, CHROMA_PTR);
        assert_eq!(layout.src_pitches, [128, 128]);
        assert_eq!(layout.cuda_context, None);
    }

    /// Non-`Nvdec` handles are rejected before the guard is touched.
    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn method_rejects_non_nvdec_handle() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 64,
                height: 48,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw.nvdec_layout().expect_err("Software handle must fail");
        assert!(err.to_string().contains("Nvdec"), "unexpected error: {err}");
    }

    /// An `Nvdec` handle without a live guard fails closed. It never
    /// reads freed memory.
    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn method_needs_live_guard() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Nvdec {
                cu_device_ptr: LUMA_PTR,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw.nvdec_layout().expect_err("missing guard must fail");
        assert!(
            err.to_string().contains("drop guard"),
            "unexpected error: {err}"
        );
    }
}

