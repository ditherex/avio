//! Hardware accelerator context setup.
//!
//! Creates the `AVBufferRef *hw_device_ctx` that FFmpeg uses to allocate
//! hardware frames on the GPU. Each [`HwAccelKind`] maps to a specific
//! `AVHWDeviceType`:
//!
//! | [`HwAccelKind`]         | `AVHWDeviceType`                  |
//! |-------------------------|-----------------------------------|
//! | `Vaapi`                 | `AV_HWDEVICE_TYPE_VAAPI`          |
//! | `Nvdec`                 | `AV_HWDEVICE_TYPE_CUDA`           |
//! | `VideoToolbox`          | `AV_HWDEVICE_TYPE_VIDEOTOOLBOX`   |
//! | `D3d11va`               | `AV_HWDEVICE_TYPE_D3D11VA`        |
//! | `Software`              | *(no hw device)*                  |
//!
//! The returned [`HwDeviceCtx`] is held by the [`crate::decoder::VideoDecoder`]
//! and its `AVBufferRef *` pointer is set as `avctx->hw_device_ctx` before the
//! codec is opened.
//!
//! ## DRM fd (Linux/VAAPI)
//!
//! On Linux with VAAPI, `HwDeviceCtx` also opens and owns the DRM render node
//! file descriptor that was used to initialise the device.  The interop layer
//! (`engine-interop`) uses this fd to call `vaGetDisplayDRM` + `vaExportSurfaceHandle`
//! when importing a decoded surface into Vulkan via DMA-BUF.

use crate::{DecodeError, HwAccelKind};

// ── HwDeviceCtx ─────────────────────────────────────────────────────────────

/// Opaque hardware device context, wrapping an `AVBufferRef *hw_device_ctx`.
///
/// Drop releases the FFmpeg reference via `av_buffer_unref` and, on Linux/VAAPI,
/// closes the DRM render node fd.
pub struct HwDeviceCtx {
    /// Which acceleration path this context represents.
    pub kind: HwAccelKind,

    /// Owned `AVBufferRef *`. Non-null with the `ffmpeg` feature when the
    /// device was created successfully. Do not dereference outside of
    /// `engine-decode` internals.
    #[cfg(feature = "ffmpeg")]
    pub(crate) av_hw_device_ctx: *mut ffmpeg_sys_next::AVBufferRef,

    /// On Linux with VAAPI: the DRM render node fd that was opened to create
    /// the device context.  Kept alive so the interop layer can call
    /// `vaGetDisplayDRM` to open a VA display for surface export.
    ///
    /// Wrapped in `OwnedFd` so it is automatically closed when this struct
    /// is dropped.
    #[cfg(all(feature = "ffmpeg", target_os = "linux"))]
    pub(crate) drm_render_fd: Option<std::os::unix::io::OwnedFd>,
}

// SAFETY: `AVBufferRef` is internally reference-counted (atomically). Moving
// the owning pointer to another thread is safe; the internal refcount handles
// concurrent non-mutating operations.
unsafe impl Send for HwDeviceCtx {}
unsafe impl Sync for HwDeviceCtx {}

impl Drop for HwDeviceCtx {
    fn drop(&mut self) {
        #[cfg(feature = "ffmpeg")]
        // SAFETY: av_hw_device_ctx was returned by av_hwdevice_ctx_create (or
        // is null). av_buffer_unref decrements the refcount and frees the
        // allocation when it reaches zero.
        unsafe {
            if !self.av_hw_device_ctx.is_null() {
                ffmpeg_sys_next::av_buffer_unref(&mut self.av_hw_device_ctx);
            }
        }
        // `drm_render_fd: Option<OwnedFd>` closes automatically via its own Drop.
    }
}

impl HwDeviceCtx {
    /// Create a hardware device context for `kind`.
    ///
    /// `device_path` — for VAAPI, the DRM render node path (e.g.
    /// `"/dev/dri/renderD128"`). Pass `None` to use the default.
    ///
    /// `native_device` — a pre-created GPU device handle (e.g. `VkDevice`,
    /// `ID3D11Device *`, `MTLDevice`). When `None`, FFmpeg opens its own.
    pub fn create(
        kind: HwAccelKind,
        device_path: Option<&str>,
        _native_device: Option<*mut std::ffi::c_void>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (kind, device_path);
            return Err(DecodeError::NotBuilt);
        }

        #[cfg(feature = "ffmpeg")]
        {
            use ffmpeg_sys_next::*;
            use std::ffi::CString;

            let av_type = match kind {
                HwAccelKind::Vaapi => AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                HwAccelKind::Nvdec => AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
                HwAccelKind::VideoToolbox => AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
                HwAccelKind::D3d11va => AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
                HwAccelKind::Software => {
                    // Software decode uses no hardware device: return an empty
                    // context whose `av_hw_device_ctx` is null. `av_ref()` then
                    // yields NULL, which keeps `avctx->hw_device_ctx` NULL (the
                    // FFmpeg software path).
                    return Ok(HwDeviceCtx {
                        kind,
                        av_hw_device_ctx: std::ptr::null_mut(),
                        #[cfg(target_os = "linux")]
                        drm_render_fd: None,
                    });
                }
            };

            // Build the device path C string. For VAAPI, default to the first
            // DRM render node (matches mpv's vaapi_conf default).
            let default_path: &str = match kind {
                HwAccelKind::Vaapi => "/dev/dri/renderD128",
                _ => "",
            };
            let path_str = device_path.unwrap_or(default_path);
            let c_device = if path_str.is_empty() {
                None
            } else {
                Some(
                    CString::new(path_str).map_err(|_| DecodeError::HwAccelInit {
                        accel: kind,
                        msg: format!("invalid device path: {path_str:?}"),
                    })?,
                )
            };
            let c_device_ptr = c_device
                .as_ref()
                .map(|s| s.as_ptr())
                .unwrap_or(std::ptr::null());

            // ── Linux/VAAPI: open the DRM render node fd ──────────────────────
            // We open the fd ourselves (before av_hwdevice_ctx_create) so we
            // can hand it to the interop layer later for vaExportSurfaceHandle.
            // FFmpeg opens its own fd internally; our copy is independent.
            #[cfg(target_os = "linux")]
            let drm_render_fd: Option<std::os::unix::io::OwnedFd> = if kind == HwAccelKind::Vaapi
                && !path_str.is_empty()
            {
                use std::os::unix::io::OwnedFd;
                use std::os::fd::FromRawFd as _;
                let c_path = CString::new(path_str).ok();
                let fd = c_path
                    .as_ref()
                    .map(|p| {
                        // SAFETY: p is a valid NUL-terminated C string.
                        unsafe { libc::open(p.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) }
                    })
                    .unwrap_or(-1);
                if fd >= 0 {
                    tracing::debug!(path = path_str, fd, "opened DRM render node for VAAPI interop");
                    // SAFETY: fd is a valid, open file descriptor we just created.
                    Some(unsafe { OwnedFd::from_raw_fd(fd) })
                } else {
                    // Non-fatal: log a warning; the interop layer will fail at
                    // export time with a clearer message.
                    tracing::warn!(
                        path = path_str,
                        "failed to open DRM render node (errno={}); \
                         VAAPI→Vulkan interop will not work",
                        unsafe { *libc::__errno_location() }
                    );
                    None
                }
            } else {
                None
            };

            let mut av_hw_device_ctx: *mut AVBufferRef = std::ptr::null_mut();

            // SAFETY: All pointers are either null or freshly created CStrings
            // that live until after this call. av_hwdevice_ctx_create sets
            // av_hw_device_ctx on success and leaves it null on failure.
            let ret = unsafe {
                av_hwdevice_ctx_create(
                    &mut av_hw_device_ctx,
                    av_type,
                    c_device_ptr,
                    std::ptr::null_mut(), // no extra AVDictionary options
                    0,                    // flags (unused for now)
                )
            };

            if ret < 0 || av_hw_device_ctx.is_null() {
                return Err(DecodeError::HwAccelInit {
                    accel: kind,
                    msg: format!(
                        "av_hwdevice_ctx_create failed (ret={ret}) for path {:?}",
                        device_path.unwrap_or(default_path)
                    ),
                });
            }

            tracing::debug!(
                accel = %kind,
                path  = device_path.unwrap_or(default_path),
                "created hw device context"
            );

            Ok(HwDeviceCtx {
                kind,
                av_hw_device_ctx,
                #[cfg(target_os = "linux")]
                drm_render_fd,
            })
        }
    }

    /// The [`HwAccelKind`] this context was created for.
    pub fn kind(&self) -> HwAccelKind {
        self.kind
    }

    /// Raw DRM render node fd for VA-API surface export (Linux/VAAPI only).
    ///
    /// Returns `-1` when:
    /// * Not on Linux, or not a VAAPI device context, or
    /// * The DRM fd could not be opened (already logged as a warning).
    ///
    /// The fd is owned by this `HwDeviceCtx` and valid for its entire lifetime.
    /// Callers must not close or duplicate it without coordinating with the
    /// owner — use it read-only for `vaGetDisplayDRM`.
    #[cfg(all(feature = "ffmpeg", target_os = "linux"))]
    pub(crate) fn drm_fd(&self) -> std::os::unix::io::RawFd {
        use std::os::unix::io::AsRawFd;
        self.drm_render_fd.as_ref().map(|f| f.as_raw_fd()).unwrap_or(-1)
    }

    /// Obtain a new reference to the underlying `AVBufferRef`.
    ///
    /// The caller is responsible for calling `av_buffer_unref` on the
    /// returned pointer. Returns null without the `ffmpeg` feature, and also
    /// when this context has no device (software decode).
    #[cfg(feature = "ffmpeg")]
    pub(crate) fn av_ref(&self) -> *mut ffmpeg_sys_next::AVBufferRef {
        if self.av_hw_device_ctx.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: av_hw_device_ctx is valid (non-null); av_buffer_ref increments
        // its internal refcount atomically and returns a new owning pointer.
        unsafe { ffmpeg_sys_next::av_buffer_ref(self.av_hw_device_ctx) }
    }

    /// Raw pointer to the underlying `AVBufferRef` (not a new reference).
    ///
    /// The pointer is valid for the lifetime of this `HwDeviceCtx`.
    #[cfg(feature = "ffmpeg")]
    pub(crate) fn as_ptr(&self) -> *mut ffmpeg_sys_next::AVBufferRef {
        self.av_hw_device_ctx
    }
}
