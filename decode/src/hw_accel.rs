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
//! | `MediaCodec`            | `AV_HWDEVICE_TYPE_MEDIACODEC`     |
//! | `Vdpau`                 | `AV_HWDEVICE_TYPE_VDPAU`          |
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

// ── Local AVD3D11VA* declarations ────────────────────────────────────────────
//
// `ffmpeg-sys-next` does not bind `libavutil/hwcontext_d3d11va.h` in ANY
// version (verified in `docs/20` §5.3 against FFmpeg 7.1: the generated
// `AVHWDeviceContext` has no D3D11 fields). Do NOT patch the `-sys` crate;
// declare the C-layout prefix locally with `*mut c_void` COM pointers
// instead. Layouts below are verbatim from the FFmpeg 7.1 header
// (`libavutil/hwcontext_d3d11va.h`), stable across 7→8 per docs/22 §5.
//
// Only the fields avio touches are named; the structs are prefix declarations
// and must never be constructed in Rust — they alias FFmpeg-owned memory.

/// `D3D11_BIND_SHADER_RESOURCE` (0x8) from `d3d11.h`.
///
/// Needed on Linux where there is no `windows-rs` to name it. The frames
/// context must carry this bit or the import path cannot sample the texture
/// (mpv `video/d3d.c:144-156` sets it in `d3d11_refine_hwframes`; our import
/// fails closed without it).
#[cfg(feature = "ffmpeg")]
pub(crate) const D3D11_BIND_SHADER_RESOURCE_U32: u32 = 0x8;

/// Prefix of FFmpeg's `AVD3D11VADeviceContext` (first 7 pointer-sized fields).
///
/// Field order from `hwcontext_d3d11va.h`: `device`, `device_context`,
/// `video_device`, `video_context`, `lock`, `unlock`, `lock_ctx`. `device` is
/// the only mandatory field (mpv `video/d3d.c:160-174` sets exactly that one
/// in `d3d11_wrap_device_ref` and lets `av_hwdevice_ctx_init` derive the rest).
#[cfg(feature = "ffmpeg")]
#[repr(C)]
pub(crate) struct AvD3D11VADeviceContext {
    /// `ID3D11Device *`. Set by us on the wrap path.
    pub(crate) device: *mut std::ffi::c_void,
    /// `ID3D11DeviceContext *`. Derived by FFmpeg on init when left null.
    pub(crate) device_context: *mut std::ffi::c_void,
    /// `ID3D11VideoDevice *`. Derived by FFmpeg on init when left null.
    pub(crate) video_device: *mut std::ffi::c_void,
    /// `ID3D11VideoContext *`. Derived by FFmpeg on init when left null.
    pub(crate) video_context: *mut std::ffi::c_void,
    /// Recursive lock callback (see the lock section below).
    pub(crate) lock: Option<unsafe extern "C" fn(lock_ctx: *mut std::ffi::c_void)>,
    /// Recursive unlock callback.
    pub(crate) unlock: Option<unsafe extern "C" fn(lock_ctx: *mut std::ffi::c_void)>,
    /// Opaque context for the callbacks. Unused (the lock is process-global);
    /// always null.
    pub(crate) lock_ctx: *mut std::ffi::c_void,
}

/// Prefix of FFmpeg's `AVD3D11VAFramesContext`.
///
/// Field order from `hwcontext_d3d11va.h`: `texture` (`ID3D11Texture2D *`),
/// `BindFlags` (`UINT`), `MiscFlags` (`UINT`), `texture_infos`. The refine
/// step in `decoder.rs` ORs `D3D11_BIND_SHADER_RESOURCE` into `bind_flags`
/// exactly like mpv's `d3d11_refine_hwframes` (`video/d3d.c:144-156`).
#[cfg(feature = "ffmpeg")]
#[repr(C)]
pub(crate) struct AvD3D11VAFramesContext {
    /// `ID3D11Texture2D *`. Null on the decode path (FFmpeg allocates the
    /// array texture when `initial_pool_size > 0`).
    pub(crate) texture: *mut std::ffi::c_void,
    /// `D3D11_TEXTURE2D_DESC.BindFlags` for texture creation.
    pub(crate) bind_flags: u32,
    /// `D3D11_TEXTURE2D_DESC.MiscFlags` for texture creation.
    pub(crate) misc_flags: u32,
    /// `AVD3D11FrameDescriptor *`. Null on the decode path.
    pub(crate) texture_infos: *mut std::ffi::c_void,
}

// ── D3D11VA recursive lock ───────────────────────────────────────────────────
//
// `hwcontext_d3d11va.h`: the device lock "must be recursive" and protects
// `device_context` + `video_context` + the staging texture only. FFmpeg
// installs a private internal mutex when the wrap path leaves `lock` unset —
// which would NOT serialise with avio's render thread on the same shared
// device. So the wrap path installs THESE callbacks instead, backed by a
// process-global recursive mutex that the render thread takes around its own
// immediate-context calls (Track C wires that side; see
// `D3dDevice::enter_device_lock` for the device-owned half).
//
// Why a static: the callbacks are `extern "C"` with no lifetime — a
// heap-owned mutex tied to `HwDeviceCtx` could dangle, because `HwDeviceCtx`
// drops before the codec context in `VideoDecoder` while FFmpeg may still
// call `lock` during `avcodec_free_context` (the `AVBufferRef` refcount keeps
// the device alive past our struct). A `static` has no lifetime to violate;
// sharing one lock across devices only adds (correct) serialisation.
// One lock, no lock-ordering problem (docs/19 §1a).
#[cfg(feature = "ffmpeg")]
static D3D11VA_LOCK: parking_lot::ReentrantMutex<()> = parking_lot::ReentrantMutex::new(());

// Per-thread stack of held `D3D11VA_LOCK` guards.
//
// C lock/unlock pairs have no guard object to hand back, so each `lock()`
// pushes its guard here and each `unlock()` pops (drops) one. Nesting is
// per-thread and `ReentrantMutex` permits it; cross-thread calls block.
// Every wait inside is bounded by FFmpeg's own decode timeouts — the mutex
// itself never sleeps unboundedly beyond what the holder holds it for.
#[cfg(feature = "ffmpeg")]
thread_local! {
    static D3D11VA_GUARDS: std::cell::RefCell<Vec<parking_lot::ReentrantMutexGuard<'static, ()>>> =
        std::cell::RefCell::new(Vec::new());
}

/// FFmpeg `lock` callback: take the shared D3D11VA lock (recursive).
#[cfg(feature = "ffmpeg")]
unsafe extern "C" fn d3d11va_lock_fn(_lock_ctx: *mut std::ffi::c_void) {
    // `D3D11VA_LOCK` is a `static`, so this borrow is `'static` and the
    // guard may live in the thread-local stack indefinitely.
    let guard: parking_lot::ReentrantMutexGuard<'static, ()> = D3D11VA_LOCK.lock();
    D3D11VA_GUARDS.with(|stack| stack.borrow_mut().push(guard));
}

/// FFmpeg `unlock` callback: release one level of the shared D3D11VA lock.
#[cfg(feature = "ffmpeg")]
unsafe extern "C" fn d3d11va_unlock_fn(_lock_ctx: *mut std::ffi::c_void) {
    let popped = D3D11VA_GUARDS.with(|stack| stack.borrow_mut().pop());
    if popped.is_none() {
        // Unbalanced unlock: FFmpeg misbehaving, not something we can repair
        // from here. Loud, not silent — but unlock has no failure channel.
        tracing::error!("d3d11va unlock without a matching lock (FFmpeg bug?)");
    }
    // Dropping `popped` releases one level (or does nothing when `None`).
}

/// Take the shared D3D11VA lock from Rust code.
///
/// Render-thread half of the contract above (Track C): every avio
/// immediate-context call on a D3D11VA-shared device happens inside this
/// guard, as does every FFmpeg decode-thread call via the C callbacks. The
/// guard is recursive per thread, so nested FFmpeg callbacks are safe as long
/// as each acquisition is dropped exactly once (RAII does that).
#[cfg(feature = "ffmpeg")]
pub(crate) fn lock_d3d11va_shared() -> parking_lot::ReentrantMutexGuard<'static, ()> {
    D3D11VA_LOCK.lock()
}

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
    ///
    /// For `HwAccelKind::D3d11va` with `Some(device_ptr)`, the wrap path is
    /// used (Blocker B, docs/22 §4 step 3): `av_hwdevice_ctx_alloc(D3D11VA)`
    /// → store the caller's device → install the shared recursive lock
    /// callbacks → `av_hwdevice_ctx_init`, mirroring mpv's
    /// `d3d11_wrap_device_ref` (`video/d3d.c:160-174`).
    ///
    /// # Safety contract on the wrap path
    ///
    /// Freeing the hw device context Releases the stored device
    /// unconditionally ("it does not matter whether it was user-allocated" —
    /// `hwcontext_d3d11va.h`). The caller must therefore pass a pointer it
    /// has `AddRef`'d for FFmpeg to own (on Windows: one `D3dDevice` clone's
    /// worth); this function adds no reference itself because the decode
    /// crate cannot touch COM. Never release more than was `AddRef`'d
    /// (docs/19 §1a).
    pub fn create(
        kind: HwAccelKind,
        device_path: Option<&str>,
        native_device: Option<*mut std::ffi::c_void>,
    ) -> Result<Self, DecodeError> {
        #[cfg(not(feature = "ffmpeg"))]
        {
            let _ = (kind, device_path, native_device);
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
                // `AV_HWDEVICE_TYPE_MEDIACODEC` (`libavutil/hwcontext.h:38`).
                // The device is Surface-backed by design; creation itself
                // fails closed at the gate below until the NDK wave wires it.
                HwAccelKind::MediaCodec => AVHWDeviceType::AV_HWDEVICE_TYPE_MEDIACODEC,
                // `AV_HWDEVICE_TYPE_VDPAU` (`libavutil/hwcontext.h:29`).
                // The device context itself carries only the VDPAU device +
                // proc-address table (`AVVDPAUDeviceContext { device,
                // get_proc_address }`, `libavutil/hwcontext_vdpau.h:35-38`);
                // the frames-context hwctx is unused (`:41`). Creation runs
                // the generic path below (standalone, like mpv's
                // `vdpau_create_standalone`, `video/vdpau.c:562-...`).
                HwAccelKind::Vdpau => AVHWDeviceType::AV_HWDEVICE_TYPE_VDPAU,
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

            // ── MediaCodec surface gate (Android Phase 7 decode-shape slice) ──
            // The device is Surface-backed by design: `AVMediaCodecDeviceContext
            // { surface, native_window, create_window }`
            // (`libavutil/hwcontext_mediacodec.h:27-59`), and our path always
            // receives a real app surface (docs/31 §2a, §5). Without one there
            // is nothing FFmpeg can decode with, so fail closed HERE — never
            // attempt a surfaceless device that would misreport success.
            //
            // NDK-wave remainder (docs/31 M2, device proofs §7.1–2): thread the
            // harness `ANativeWindow *` through `native_device`, then
            // `av_hwdevice_ctx_alloc(MEDIACODEC)` → store `surface` → init
            // (mpv `video/out/hwdec/hwdec_aimagereader.c:92-105`), plus the
            // per-codec `AVMediaCodecContext` surface binding
            // (`libavcodec/mediacodec.h:33-60`). No `ndk`/`jni` crates this
            // slice (D4 deps land with the NDK wave that can compile them).
            if kind == HwAccelKind::MediaCodec {
                return Err(DecodeError::HwAccelInit {
                    accel: kind,
                    msg: "MediaCodec decode needs an app ANativeWindow surface \
                          (native_device); surface wiring lands with the Android \
                          NDK wave (docs/31 M2)"
                        .into(),
                });
            }
            // ── D3D11VA wrap path (Blocker B) ────────────────────────────────
            // A caller-supplied `ID3D11Device *` means decode must run on OUR
            // shared device (single-device rule, docs/19 §1f), not on one
            // FFmpeg creates internally. `av_hwdevice_ctx_create` cannot take
            // a device, so allocate + fill + init by hand.
            if kind == HwAccelKind::D3d11va {
                if let Some(device_ptr) = native_device {
                    return Self::create_wrapped_d3d11va(device_ptr);
                }
            }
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
            let drm_render_fd: Option<std::os::unix::io::OwnedFd> =
                if kind == HwAccelKind::Vaapi && !path_str.is_empty() {
                    use std::os::fd::FromRawFd as _;
                    use std::os::unix::io::OwnedFd;
                    let c_path = CString::new(path_str).ok();
                    let fd = c_path
                        .as_ref()
                        .map(|p| {
                            // SAFETY: p is a valid NUL-terminated C string.
                            unsafe { libc::open(p.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) }
                        })
                        .unwrap_or(-1);
                    if fd >= 0 {
                        tracing::debug!(
                            path = path_str,
                            fd,
                            "opened DRM render node for VAAPI interop"
                        );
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
                // ── VDPAU X11/display gate note (readback-first arm) ──
                // VDPAU standalone creation opens an X11 display: mpv
                // `video/vdpau.c:565-567` runs `XInitThreads` then
                // `XOpenDisplay(NULL)`, and FFmpeg's device string is the
                // display name (`None` here means `$DISPLAY`). This box has
                // no X server and no VDPAU-capable driver (`ldconfig` shows
                // neither libvdpau nor libX11), so creation fails closed
                // here with the FFmpeg return code below — never faked
                // green. `device_path`, when given, is the X11 display name.
                // VDPAU is always standalone: there is no wrap path (that
                // would need X11 `Display *` handling this crate does not
                // vendor), so `native_device` is ignored for this kind.
                // Nouveau-box remainder: re-run `HwDeviceCtx::create(Vdpau,
                // None, None)` under a running X11 session on VDPAU-capable
                // (Nouveau/NVIDIA) hardware — see the ignored device proof
                // `hw_vdpau_negotiation_and_first_frame` in `decoder.rs`.
                let mut msg = format!(
                    "av_hwdevice_ctx_create failed (ret={ret}) for path {:?}",
                    device_path.unwrap_or(default_path)
                );
                if kind == HwAccelKind::Vdpau {
                    msg.push_str(
                        "; VDPAU needs a running X11 display plus a VDPAU-capable \
                         driver (Nouveau/NVIDIA); box proof needs VDPAU-capable hardware",
                    );
                }
                return Err(DecodeError::HwAccelInit { accel: kind, msg });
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

    /// Wrap a caller-supplied `ID3D11Device *` in an `AVHWDeviceContext`
    /// (Blocker B, docs/22 §4 step 3).
    ///
    /// Mirrors mpv's `d3d11_wrap_device_ref` (`video/d3d.c:160-174`):
    /// `av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA)` → store `device`
    /// (the only mandatory field) → install the shared recursive lock
    /// callbacks → `av_hwdevice_ctx_init` (FFmpeg derives `device_context` /
    /// `video_device` / `video_context` from it). On init failure the
    /// allocation is released (mpv: `av_buffer_unref(&device_ref)`).
    ///
    /// Capability gate at wrap (mpv `video/d3d.c:74-82`
    /// `d3d11_check_decoding`: `CheckFormatSupport(NV12) & BIND_DECODER`) is
    /// enforced by `D3dDevice` at creation, not here — the decode crate has
    /// no COM access. The 11.1 render-side requirement (mpv
    /// `video/out/d3d11/hwdec_d3d11va.c:120-126`) is likewise a device-creation
    /// concern (our floor is FL 11.0 with format gates; 11.1 QI happens where
    /// the render objects are built, Track C).
    ///
    /// # Safety
    ///
    /// `device_ptr` must be a live `ID3D11Device *` that the caller has
    /// `AddRef`'d for FFmpeg to own (see [`HwDeviceCtx::create`]). On Linux
    /// this always fails closed at `av_hwdevice_ctx_init` (no D3D runtime) —
    /// which is the correct behaviour for a Windows-only path compiled here.
    #[cfg(feature = "ffmpeg")]
    fn create_wrapped_d3d11va(device_ptr: *mut std::ffi::c_void) -> Result<Self, DecodeError> {
        use ffmpeg_sys_next::*;

        if device_ptr.is_null() {
            return Err(DecodeError::HwAccelInit {
                accel: HwAccelKind::D3d11va,
                msg: "wrap path given a null ID3D11Device pointer".into(),
            });
        }

        // SAFETY: all FFI below. `device_ref` is either null (checked) or a
        // freshly allocated device context owned by us until return.
        unsafe {
            let device_ref = av_hwdevice_ctx_alloc(AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
            if device_ref.is_null() {
                return Err(DecodeError::HwAccelInit {
                    accel: HwAccelKind::D3d11va,
                    msg: "av_hwdevice_ctx_alloc(D3D11VA) failed (OOM)".into(),
                });
            }

            // From here every failure path must release the allocation.
            let result: Result<(), &'static str> = (|| {
                let device_ctx = &mut *((*device_ref).data as *mut AVHWDeviceContext);
                if device_ctx.hwctx.is_null() {
                    return Err("av_hwdevice_ctx_alloc returned a context with null hwctx");
                }
                // `hwctx` aliases FFmpeg-owned memory with the C layout of
                // `AvD3D11VADeviceContext`; only the prefix fields are touched.
                let hwctx = &mut *(device_ctx.hwctx as *mut AvD3D11VADeviceContext);
                hwctx.device = device_ptr;
                // Leave device_context/video_device/video_context null for
                // FFmpeg to derive on init (mpv sets nothing else either).
                // Install OUR recursive callbacks (see the lock section at the
                // top of this file for why FFmpeg's internal default is not
                // acceptable on a shared device).
                hwctx.lock = Some(d3d11va_lock_fn);
                hwctx.unlock = Some(d3d11va_unlock_fn);
                hwctx.lock_ctx = std::ptr::null_mut();

                let ret = av_hwdevice_ctx_init(device_ref);
                if ret < 0 {
                    return Err("av_hwdevice_ctx_init failed for the wrapped D3D11 device \
                                (capability gate? wrong device? non-Windows host?)");
                }
                Ok(())
            })();

            if let Err(msg) = result {
                let mut unref = device_ref;
                av_buffer_unref(&mut unref);
                return Err(DecodeError::HwAccelInit {
                    accel: HwAccelKind::D3d11va,
                    msg: format!("D3D11VA wrap path failed: {msg}"),
                });
            }

            tracing::debug!("wrapped caller-supplied ID3D11Device for D3D11VA decode");

            Ok(HwDeviceCtx {
                kind: HwAccelKind::D3d11va,
                av_hw_device_ctx: device_ref,
                #[cfg(target_os = "linux")]
                drm_render_fd: None,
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
        self.drm_render_fd
            .as_ref()
            .map(|f| f.as_raw_fd())
            .unwrap_or(-1)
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
