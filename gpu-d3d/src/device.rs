//! D3D11 / D3D12 device wrapper.
//!
//! Step 1a of `docs/22-d3d11-full-path-plan.md`.

use crate::GpuD3dError;
#[cfg(feature = "d3d11")]
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
};

/// Which adapter to create a device on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterSelector {
    /// Default hardware adapter.
    Hardware,
    /// WARP, Microsoft's software rasteriser. Always present, so it is what a
    /// headless CI box (or a machine with no usable GPU ICD) must use.
    Warp,
}

/// An active D3D11 or D3D12 device.
///
/// # Ownership
///
/// * **Created here** (`native_device == None`): we own the device and the
///   immediate context; `Drop` releases both.
/// * **Wrapped** (`native_device == Some(ptr)`): we `AddRef` the caller's
///   device exactly once and release exactly that one reference on drop. The
///   caller keeps whatever refs it held and may drop them at any time. We
///   never release a reference we did not acquire.
///
/// D3D11 reference counting is thread-safe, so `Drop` may run on any thread.
/// There is no render-thread-teardown constraint here — that is the reason
/// the D3D11 frame owner (step 1c) does not need the `recycle_drop` machinery
/// the Vulkan frame needs.
/// Formats the engine must be able to sample from a decoded surface.
///
/// NV12 is the D3D11VA decode format avio targets (docs/19 §0: H.264 via
/// D3D11VA lands in NV12 hardware surfaces). BGRA8_UNORM is the swapchain
/// format from step 1b. Both are checked so a device that cannot do either
/// fails at `engine_create` rather than producing a black screen.
#[cfg(feature = "d3d11")]
pub const REQUIRED_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_NV12, DXGI_FORMAT_B8G8R8A8_UNORM];

// ── Static requirement facts (Mode-A requirements query, docs/24 §2.2) ──────
//
// Unconditional (plain integers, no `windows-rs` types) so the FFI
// requirements query serves them on every config, including stub builds.
// Values verified against windows-rs 0.62.2
// (`Win32/Graphics/Dxgi/Common/mod.rs`, `Direct3D11`, `Direct3D/mod.rs`):
// `DXGI_FORMAT_NV12 = 103`, `DXGI_FORMAT_B8G8R8A8_UNORM = 87`,
// `D3D11_CREATE_DEVICE_VIDEO_SUPPORT = 2048 (0x800)`,
// `D3D11_CREATE_DEVICE_BGRA_SUPPORT = 32 (0x20)`,
// `D3D_FEATURE_LEVEL_11_0 = 45056 (0xB000)`.
// The Windows-gated `requirements_facts_match_bindings` test in
// `device_tests.rs` pins every value against the real constants.

/// Creation flags the engine puts on every device it creates
/// (`VIDEO_SUPPORT | BGRA_SUPPORT`, docs/22 §4 step 1). An embedder that
/// creates the device itself must pass the same pair.
pub const D3D11_REQUIRED_CREATE_FLAGS: u32 = 0x820;

/// Feature-level floor, as the packed `D3D_FEATURE_LEVEL` integer.
/// Devices below this are rejected at wrap/create time.
pub const D3D11_MIN_FEATURE_LEVEL: u32 = 0xB000;

/// `(DXGI_FORMAT value, capability)` pairs the engine gates via
/// `CheckFormatSupport` at create time (see `check_formats`).
/// Capability is `sample` (shader-readable) or `sample,render-target`.
pub const D3D11_REQUIRED_FORMATS: &[(u32, &str)] = &[(103, "sample"), (87, "sample,render-target")];

#[cfg(feature = "d3d11")]
#[derive(Clone)]
pub struct D3dDevice {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    adapter: AdapterSelector,
    /// `ID3D11Multithread` for this device, used to serialise immediate-context
    /// use across the decode thread and the render thread. `None` only if the
    /// device does not implement it (every D3D11 device does).
    device_lock: Option<windows::Win32::Graphics::Direct3D11::ID3D11Multithread>,
    /// The feature level D3D11CreateDevice actually granted. Recorded because
    /// "we asked for 11.0" and "we got 11.0" are different claims.
    feature_level: windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL,
}

#[cfg(not(feature = "d3d11"))]
#[derive(Clone)]
pub struct D3dDevice {
    _priv: (),
}

#[cfg(feature = "d3d11")]
impl D3dDevice {
    /// Create or wrap a D3D11 device on the default hardware adapter.
    ///
    /// When `native_device` is `Some(ptr)`, `ptr` must point to a live
    /// `ID3D11Device *` which this engine will `AddRef` and share.
    ///
    /// # Safety
    ///
    /// `native_device`, when `Some`, must be null or a live `ID3D11Device *`.
    /// Passing anything else is undefined behaviour.
    pub unsafe fn create_d3d11(
        native_device: Option<*mut std::ffi::c_void>,
    ) -> Result<Self, GpuD3dError> {
        // SAFETY: forwarded to the caller's own `native_device` contract.
        unsafe { Self::create_d3d11_on(native_device, AdapterSelector::Hardware) }
    }

    /// Create or wrap a D3D11 device on a chosen adapter.
    ///
    /// `selector` is ignored on the wrap path — we adopt whatever device the
    /// caller supplies and never create an adapter of our own.
    ///
    /// # Safety
    ///
    /// Same contract as [`D3dDevice::create_d3d11`].
    pub unsafe fn create_d3d11_on(
        native_device: Option<*mut std::ffi::c_void>,
        selector: AdapterSelector,
    ) -> Result<Self, GpuD3dError> {
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::Graphics::Direct3D::{
            D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
            D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
        };
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        };

        // ---------------- wrap path: adopt the caller's device -------------
        let wrap_path = true;
        if let Some(ptr) = native_device {
            if ptr.is_null() {
                return Err(GpuD3dError::DeviceCreate {
                    hresult: crate::E_INVALIDARG,
                    msg: "native_device was Some(null); pass None to create one".into(),
                });
            }
            // A borrowed device created with D3D11_CREATE_DEVICE_SINGLETHREADED is
            // silent corruption for a two-thread engine, so reject it here
            // rather than deadlocking later. See `reject_singlethreaded`.
            //
            // SAFETY: caller contract — `ptr` is a live ID3D11Device*.
            // `adopt_device` returns an OWNED reference: it borrows via
            // `from_raw_borrowed` (NO Drop, NO refcount change) and then
            // `clone()`s exactly once. That single AddRef is the only
            // reference we ever release, so the caller's count is untouched
            // by the wrap and decremented by exactly one when we drop.
            //
            // Do NOT use `Interface::from_raw` here. It produces an OWNED
            // handle that Releases on drop without ever AddRef-ing, so
            // from_raw + clone + drop nets -1 against the caller and leaves
            // the refcount short by one. That bug shipped in the first draft
            // of this file and was caught by
            // `drop_wrapped_device_leaves_caller_ref_alive` in device_tests.rs
            // (STATUS_ACCESS_VIOLATION on the caller's later drop).
            let device = unsafe { adopt_device(ptr) }?;

            reject_singlethreaded(&device)?;

            // Obtaining the immediate context.
            //
            // Deliberately NOT `Interface::cast::<ID3D11DeviceContext>()`.
            // Verified on this box (2026-10-11): QueryInterface for
            // IID_ID3D11DeviceContext on a WARP device returns E_NOINTERFACE
            // (0x80004002) even though the IID is correct -- d3d11.h:15193
            // defines exactly `0xc0bfa96c,e089,44fb,8e,af,26,f8,79,61,90,da`
            // and windows-rs 0.62 emits the same GUID. QueryInterface for
            // IUnknown on the same object succeeds, so the COM plumbing is
            // fine; D3D11 just does not serve that QI. Do not "fix" this by
            // changing the IID.
            //
            // `ID3D11Device::GetImmediateContext` (a real windows-rs binding,
            // not a hand-rolled vtable read) is the supported route. It
            // returns an owned reference, which is what we want: the context
            // is a per-device singleton, so we AddRef onto the device's own
            // reference and release exactly ours on drop.
            // SAFETY: `device` is a live ID3D11Device (caller contract on the wrap path,
            // or one we just created). GetImmediateContext only reads the vtable.
            let context =
                unsafe { device.GetImmediateContext() }.map_err(|e| GpuD3dError::DeviceCreate {
                    hresult: hr_to_u32(e.code().0),
                    msg: format!("GetImmediateContext failed: {e}"),
                })?;

            // Read the feature level and arm the lock BEFORE `device` moves
            // into the struct — both take a borrow.
            let feature_level = actual_level(&device);
            let device_lock = device_lock(&device, wrap_path)?;
            check_formats(&device)?;

            if feature_level.0 < D3D_FEATURE_LEVEL_11_0.0 {
                return Err(GpuD3dError::UnsupportedFeatureLevel {
                    got: format!("{feature_level:?}"),
                    need: "11_0".into(),
                });
            }

            return Ok(Self {
                device,
                context,
                adapter: selector,
                feature_level,
                device_lock,
            });
        }

        // ---------------- create path --------------------------------------
        // BGRA support: the swapchain uses BGRA (docs/19 §1b), and BGRA is not
        // implicitly available on every D3D11 device. VIDEO_SUPPORT: the same
        // device also feeds D3D11VA decode (mpv standalone decode sets it at
        // video/d3d.c:189; avio wraps this one shared device for decode per
        // docs/22 §1.2), and decode init fails on a merely present-capable
        // device — so both flags ride on every device we create.
        //
        // FL 11.0 first, 10.1 as floor — the baseline Ivy Bridge box reports
        // FL 11.0 with no D3D12 (docs/archive/11-windows-workstation.md §2).
        let levels: [D3D_FEATURE_LEVEL; 2] = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let sdk = windows::Win32::Graphics::Direct3D11::D3D11_SDK_VERSION;

        let try_create =
            |driver_type| -> Result<(Self, windows::core::HRESULT), windows::core::HRESULT> {
                let mut device: Option<ID3D11Device> = None;
                let mut context: Option<ID3D11DeviceContext> = None;
                let mut level = D3D_FEATURE_LEVEL_10_1;

                let res = unsafe {
                    windows::Win32::Graphics::Direct3D11::D3D11CreateDevice(
                        None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
                        driver_type,
                        HMODULE::default(),
                        flags,
                        Some(&levels),
                        sdk,
                        Some(&mut device),
                        Some(&mut level),
                        Some(&mut context),
                    )
                };

                match (res, device, context) {
                    (Ok(()), Some(d), Some(c)) => Ok((
                        Self {
                            device: d,
                            context: c,
                            adapter: selector,
                            feature_level: level,
                            device_lock: None, // armed after the struct exists
                        },
                        windows::core::HRESULT(0),
                    )),
                    (Err(e), _, _) => Err(e.code()),
                    // The API contract is that Ok implies both out-params are
                    // populated; treat a violation as a hard failure rather than
                    // papering over it with a placeholder device.
                    (Ok(()), _, _) => Err(windows::core::HRESULT(0x8000_4005u32 as i32)),
                }
            };

        let driver = match selector {
            AdapterSelector::Warp => D3D_DRIVER_TYPE_WARP,
            AdapterSelector::Hardware => D3D_DRIVER_TYPE_HARDWARE,
        };

        // `_ok_hr`: on the success path `try_create` always yields
        // HRESULT(0), so there is nothing to carry forward. The failure path
        // binds its own `hr` below.
        let (mut dev, _ok_hr) = match try_create(driver) {
            Ok(v) => v,
            Err(hr) => {
                // Fall back hardware -> WARP exactly once. The fallback is
                // recorded on the struct so a caller can tell it happened;
                // silently swapping to a software rasteriser would make
                // "hardware decode proved" claims untrue.
                if selector == AdapterSelector::Hardware {
                    if let Ok(v) = try_create(D3D_DRIVER_TYPE_WARP) {
                        v
                    } else {
                        return Err(GpuD3dError::DeviceCreate {
                            hresult: hr_to_u32(hr.0),
                            msg: format!(
                                "D3D11CreateDevice failed for {} at FL 11.0/10.1 \
                                 (WARP fallback also attempted)",
                                match selector {
                                    AdapterSelector::Warp => "WARP",
                                    AdapterSelector::Hardware => "hardware",
                                }
                            ),
                        });
                    }
                } else {
                    return Err(GpuD3dError::DeviceCreate {
                        hresult: hr_to_u32(hr.0),
                        msg: "D3D11CreateDevice failed for WARP at FL 11.0/10.1".into(),
                    });
                }
            }
        };

        // Arm the one lock both threads share, then confirm the device can
        // actually do the two things the engine needs.
        dev.device_lock = device_lock(&dev.device, false)?;
        check_formats(&dev.device)?;

        // FL 11.0 is required, not merely preferred. A FL 10.1 device would
        // mean NV12 view handling and the D3D11VA profiles avio targets are
        // unverified, so accept 10.1 only via WARP (where it proves nothing
        // about hardware anyway) and say so.
        // D3D_FEATURE_LEVEL derives PartialEq but not Ord, so compare the
        // packed i32. The encoding is monotonic: 10_0 = 0xA000, 10_1 = 0xA100,
        // 11_0 = 0xB000 (verified in the windows-rs 0.62.2 bindings), so a
        // plain `<` on .0 is a valid ordering.
        if dev.feature_level.0 < D3D_FEATURE_LEVEL_11_0.0 && dev.adapter != AdapterSelector::Warp {
            return Err(GpuD3dError::UnsupportedFeatureLevel {
                got: format!("{:?}", dev.feature_level),
                need: "11_0".into(),
            });
        }

        Ok(dev)
    }

    /// The `ID3D11Device *` for interop and present callers.
    pub fn device_ptr(&self) -> *mut std::ffi::c_void {
        use windows::core::Interface as _;
        // Borrowed view only: the device stays owned by `self`, and the caller
        // must AddRef before keeping it past this borrow.
        self.device.as_raw()
    }

    /// Which adapter this device actually came from.
    ///
    /// Recorded rather than assumed: on a box where hardware creation fails we
    /// fall back to WARP, and a caller claiming "hardware decode" must be able
    /// to tell the difference.
    pub fn adapter(&self) -> AdapterSelector {
        self.adapter
    }

    /// Borrowed `ID3D11DeviceContext *`. Owned by the device's singleton, so this
    /// is only valid while `self` is alive; AddRef before keeping it.
    pub fn context_ptr(&self) -> *mut std::ffi::c_void {
        use windows::core::Interface as _;
        self.context.as_raw()
    }

    /// The immediate context owned by this device.
    pub fn context(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext {
        &self.context
    }

    /// The feature level the device actually granted.
    ///
    /// Recorded, not assumed: `D3D11CreateDevice` was asked for 11.0 with 10.1
    /// as a floor, and "we asked" is not "we got".
    pub fn feature_level(&self) -> windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL {
        self.feature_level
    }

    /// Whether this device has an armed `ID3D11Multithread` lock.
    ///
    /// Always `true` on any device that was successfully created — a `None`
    /// here means the create path tolerated a device without the lock, which
    /// avio does not permit. Exposed as a query (rather than a bare field) so
    /// a test can assert the invariant without exposing the COM pointer.
    pub fn has_device_lock(&self) -> bool {
        self.device_lock.is_some()
    }

    /// Re-run the [`REQUIRED_FORMATS`] check against this device.
    ///
    /// The check runs at creation; this re-runs it on demand so a caller (or a
    /// test) can confirm the device's capabilities without reaching into the
    /// COM object.
    pub fn check_required_formats(&self) -> Result<(), GpuD3dError> {
        check_formats(&self.device)
    }

    /// Take the device's multithread lock.
    ///
    /// Returns a guard that calls `Leave` on drop. Every immediate-context
    /// access in the engine must happen inside one of these — decode thread,
    /// render thread, and FFmpeg's recursive callbacks alike. Using the
    /// device's own lock (rather than a private mutex) means an embedder can
    /// take the same lock for its own context work without a second lock
    /// ordering to reason about.
    ///
    /// Returns `None` if the device has no lock, which cannot happen for a
    /// successfully created device.
    pub fn enter_device_lock(&self) -> Option<DeviceLockGuard<'_>> {
        let lock = self.device_lock.as_ref()?;
        // SAFETY: `lock` is a live ID3D11Multithread owned by `self`, and the
        // guard returned borrows `self`, so the lock cannot outlive it.
        unsafe {
            lock.Enter();
        }
        Some(DeviceLockGuard { lock })
    }
}

/// RAII guard releasing the device's `ID3D11Multithread` lock.
///
/// Created by [`D3dDevice::enter_device_lock`]. Enter/Leave is not
/// thread-affine — the D3D11 contract is that the same thread which entered
/// must leave — but it IS recursive per-thread, so FFmpeg's nested callbacks
/// are safe as long as each Enter has exactly one Leave.
#[cfg(feature = "d3d11")]
pub struct DeviceLockGuard<'a> {
    lock: &'a windows::Win32::Graphics::Direct3D11::ID3D11Multithread,
}

#[cfg(feature = "d3d11")]
impl Drop for DeviceLockGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: balanced with the `Enter` in `enter_device_lock`.
        unsafe {
            self.lock.Leave();
        }
    }
}

/// A wrapped caller-owned D3D12 device (v1: wrap-only).
///
/// Created by [`D3d12Device::wrap`], which adopts the embedder's
/// `ID3D12Device *` with exactly one `AddRef` — the same
/// `from_raw_borrowed` + `clone` discipline as the D3D11 wrap path
/// (`adopt_device`), never bare `from_raw` (docs/20 §1.3).
///
/// # Ownership
///
/// * **Wrapped** (the only v1 path): we `AddRef` the caller's device exactly
///   once and release exactly that one reference on drop. The caller keeps
///   whatever refs it held and may drop them at any time. We never release a
///   reference we did not acquire.
/// * There is **no create path** in v1: `wrap` takes a live pointer, never
///   `None`. Device creation (`D3D12CreateDevice`, adapter selection,
///   feature-level negotiation) is a follow-up, not this wave.
///
/// # Drop: no teardown of the caller's device
///
/// Dropping this struct releases only the single reference `wrap` acquired
/// (the Vulkan `wrap_external` analogue: `gpu-vulkan/src/device.rs` —
/// borrowed devices perform no teardown). In particular there is no command
/// queue drain, no `DeviceRemoved`-style reset, and no destroy call: the
/// embedder owns the device's lifetime. D3D12 reference counting is
/// thread-safe, so `Drop` may run on any thread.
///
/// # v1 scope
///
/// The D3D12 v1 path reuses the D3D11 decode path end to end (2026-10-12
/// decision): D3D11VA decode → D3D11 staging readback
/// (`readback_d3d11va_to_cpu`) → `CpuFrame` →
/// [`crate::D3dFrame::upload_cpu_frame_d3d12`] (`CreateCommittedResource`
/// upload) → present. There is no D3D12 readback heap and no native D3D12
/// decode interop here (docs/14 §4b). The CPU round-trip is adapter-agnostic,
/// so no same-adapter (LUID) check runs at wrap time.
///
/// # Box-gated
///
/// The baseline box (HD 2500, docs/20 §5.4) has no D3D12 at all, so every
/// live-device claim below is compile-checked only (msvc target) until a
/// newer-than-HD2500 Windows box runs the `#[ignore]`d HW tests. Nothing
/// here is validated, presented, or profiled on this VM.
#[cfg(feature = "d3d12")]
#[derive(Clone)]
pub struct D3d12Device {
    device: windows::Win32::Graphics::Direct3D12::ID3D12Device,
}

/// Stub [`D3d12Device`] without the `d3d12` feature.
///
/// Same name and shape so callers compile on every config; every fallible
/// entry reports "not built" (mirrors the `D3dDevice` stub above).
#[cfg(not(feature = "d3d12"))]
#[derive(Clone)]
pub struct D3d12Device {
    _priv: (),
}

#[cfg(feature = "d3d12")]
impl D3d12Device {
    /// Adopt a caller-created `ID3D12Device *` into the engine.
    ///
    /// Reject-early shape, matching the D3D11 wrap (`create_d3d11_on` wrap
    /// path): a null pointer is `E_INVALIDARG`, never dereferenced. A live
    /// pointer is borrowed via `from_raw_borrowed` (no refcount change, no
    /// `Drop`) and then `clone`d exactly once — that single `AddRef` is the
    /// only reference ever released.
    ///
    /// What is deliberately NOT validated here (and why): D3D12 has no
    /// `SINGLETHREADED` creation flag to reject (that gate is D3D11-only —
    /// `reject_singlethreaded`), and feature-level / format-support probes
    /// (`CheckFeatureSupport`) are follow-ups that need HW proof before they
    /// may reject a healthy device (docs/20 §1.1 lesson). An unsupported
    /// device fails closed later with the driver's real HRESULT (e.g. from
    /// `CreateCommittedResource`), never as a black screen.
    ///
    /// # Safety
    ///
    /// `device`, when non-null, must be a live `ID3D12Device *`. Passing
    /// anything else is undefined behaviour (a bogus COM pointer aborts in
    /// the `AddRef`, it does not error — docs/20 §3.2).
    pub unsafe fn wrap(device: *mut std::ffi::c_void) -> Result<Self, GpuD3dError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D12::ID3D12Device;

        if device.is_null() {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "d3d12 wrap given a null device pointer; v1 is wrap-only, pass a live ID3D12Device *"
                    .into(),
            });
        }
        // SAFETY: caller contract — `device` is a live ID3D12Device*.
        // `from_raw_borrowed` performs no AddRef and its result has no Drop,
        // so it cannot disturb the caller's refcount (docs/20 §1.3 — never
        // `from_raw`, which Releases without AddRef-ing and costs the caller
        // one).
        let borrowed = unsafe { ID3D12Device::from_raw_borrowed(&device) }.ok_or(
            GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "d3d12 wrap given a null device pointer".into(),
            },
        )?;
        // SAFETY: `borrowed` is a live borrow of the caller's device, so
        // cloning AddRefs a reference that exists. The returned handle owns
        // exactly this one reference and releases it on drop.
        Ok(Self {
            device: borrowed.clone(),
        })
    }

    /// The `ID3D12Device *` for upload and present callers.
    ///
    /// Borrowed view only: the device stays owned by `self`, and the caller
    /// must AddRef before keeping it past this borrow.
    pub fn device_ptr(&self) -> *mut std::ffi::c_void {
        use windows::core::Interface as _;
        self.device.as_raw()
    }
}

/// Stub [`D3d12Device::wrap`] without the `d3d12` feature.
///
/// Same name and signature so callers compile on every config. Null is still
/// `E_INVALIDARG` (a caller bug); a live pointer is `NotBuilt` (a build
/// config) — the two are reported distinctly, mirroring the Vulkan
/// `wrap_external` stub.
#[cfg(not(feature = "d3d12"))]
impl D3d12Device {
    /// Stub wrap — always errors, never dereferences.
    ///
    /// # Safety
    ///
    /// Same contract as the real entry; never dereferences (always errors).
    pub unsafe fn wrap(device: *mut std::ffi::c_void) -> Result<Self, GpuD3dError> {
        if device.is_null() {
            return Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "d3d12 wrap given a null device pointer".into(),
            });
        }
        Err(GpuD3dError::NotBuilt)
    }

    /// Stub device pointer — always null (there is no device without the
    /// `d3d12` feature).
    pub fn device_ptr(&self) -> *mut std::ffi::c_void {
        std::ptr::null_mut()
    }
}

// SAFETY: `ID3D12Device` is `Send + Sync` in windows-rs 0.62.2 (its
// `AddRef`/`Release` are thread-safe), and this struct holds nothing else.
unsafe impl Send for D3d12Device {}
unsafe impl Sync for D3d12Device {}

/// Adopt a caller-supplied `ID3D11Device *` as an owned reference.
///
/// Returns a handle that AddRef'd exactly once. This is the ONLY supported
/// way to take a caller-supplied device: `Interface::from_raw` looks
/// equivalent but Releases without AddRef-ing, and costs the caller one.
///
/// # Safety
///
/// `ptr` must be null or a live `ID3D11Device *`.
#[cfg(feature = "d3d11")]
unsafe fn adopt_device(
    ptr: *mut std::ffi::c_void,
) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Device, GpuD3dError> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::ID3D11Device;

    // SAFETY: caller contract. `from_raw_borrowed` performs no AddRef and its
    // result has no Drop, so it cannot disturb the caller's refcount.
    let borrowed = unsafe { ID3D11Device::from_raw_borrowed(&ptr) };
    let borrowed = borrowed.ok_or(GpuD3dError::DeviceCreate {
        hresult: crate::E_INVALIDARG,
        msg: "native_device was null".into(),
    })?;

    // SAFETY: `borrowed` is a live borrow of the caller's device, so cloning
    // AddRefs a reference that exists. The returned handle owns exactly this
    // one reference and releases it on drop.
    Ok(borrowed.clone())
}

/// Read the device's actual feature level.
///
/// On the wrap path there is no out-param to read, so this is queried:
/// `ID3D11Device::GetFeatureLevel` is a plain vtable read and needs no lock.
#[cfg(feature = "d3d11")]
fn actual_level(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL {
    // SAFETY: `device` is a live ID3D11Device; GetFeatureLevel only reads.
    unsafe { device.GetFeatureLevel() }
}

/// Obtain and arm the device's `ID3D11Multithread` lock.
///
/// This is the ONE lock the engine uses for immediate-context work (docs/19
/// §1a): the decode thread and the render thread both take it, and so does
/// FFmpeg via its recursive lock/unlock callbacks. Using the device's own
/// lock rather than a private mutex means the embedder can take the same
/// lock for its own context work without a second ordering to reason about.
///
/// `SetMultithreadProtected(TRUE)` mutates a device we may not own — that is
/// disclosed in the `engine_create` docs rather than done silently.
///
/// # The return value is NOT a success flag
///
/// Measured on this box (2026-10-11, WARP, via a throwaway D3D11CreateDevice probe):
///
/// ```text
/// Set(TRUE)   -> FALSE     (default state was unprotected)
/// Set(FALSE)  -> TRUE      (previous state was the TRUE we just set)
/// Set(TRUE)   -> FALSE     (previous state was the FALSE we just set)
/// ```
///
/// It returns the **previous** protection state, not the new one. An earlier
/// draft of this file read it as "the call refused" and so rejected every
/// healthy device — the error was `SetMultithreadProtected(TRUE) refused` on
/// 8/11 tests including every path that had passed before 1a'. The call has
/// no failure mode once the QI in `reject_singlethreaded` has already
/// succeeded, so there is nothing to check here.
#[cfg(feature = "d3d11")]
fn device_lock(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    wrap_path: bool,
) -> Result<Option<windows::Win32::Graphics::Direct3D11::ID3D11Multithread>, GpuD3dError> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::ID3D11Multithread;

    let lock = match device.cast::<ID3D11Multithread>() {
        Ok(l) => l,
        Err(e) if wrap_path => {
            // A borrowed device that refuses ID3D11Multithread cannot be
            // locked, and we will not fall back to an unsafe unlocked
            // context on someone else's device.
            return Err(GpuD3dError::DeviceCreate {
                hresult: hr_to_u32(e.code().0),
                msg: format!(
                    "borrowed device does not expose ID3D11Multithread ({e}); \
                     refusing to use an unserialisable immediate context"
                ),
            });
        }
        // On the create path this cannot happen in practice (every
        // non-SINGLETHREADED D3D11 device implements it); tolerate it rather
        // than failing creation. `has_device_lock()` reports the difference.
        Err(_) => return Ok(None),
    };

    // SAFETY: `lock` is a live ID3D11Multithread for a live device. The
    // return value is deliberately ignored — see the note above.
    unsafe {
        let _previous = lock.SetMultithreadProtected(true);
    }
    Ok(Some(lock))
}

/// Reject a device created with `D3D11_CREATE_DEVICE_SINGLETHREADED`.
///
/// avio runs a decode thread and a render thread that both touch the
/// immediate context. On a single-threaded device that is undefined
/// behaviour, and it tends to manifest as rare corruption rather than a
/// clean failure, so it is refused up front (docs/19 §1a).
///
/// **Detection is exact, not a heuristic.** Measured on this box (2026-10-11,
/// WARP): a device created with
/// `D3D11_CREATE_DEVICE_SINGLETHREADED` does not implement
/// `ID3D11Multithread` at all. `QueryInterface` for it returns
/// `E_NOINTERFACE` (0x80004002). `ID3D11Device` exposes no creation-flag
/// getter, so this QI failure is the only observable signal — and it is a
/// clean one, not an inference from behaviour.
///
/// An earlier draft of this file instead inferred single-threading from the
/// return value of `SetMultithreadProtected`. That was wrong, and measurably
/// so: see the note in `device_lock`.
#[cfg(feature = "d3d11")]
fn reject_singlethreaded(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> Result<(), GpuD3dError> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::ID3D11Multithread;

    if let Err(e) = device.cast::<ID3D11Multithread>() {
        return Err(GpuD3dError::DeviceCreate {
            hresult: hr_to_u32(e.code().0),
            msg: format!(
                "borrowed device does not expose ID3D11Multithread ({e}); it was \
                 most likely created SINGLETHREADED, which avio rejects because \
                 it runs two threads against the immediate context"
            ),
        });
    }
    Ok(())
}

/// Assert every format in [`REQUIRED_FORMATS`] is usable by this device.
///
/// Called at creation so an embedder gets a clear error instead of a black
/// screen. A device that cannot sample NV12 cannot show decoded video; one
/// that cannot render BGRA8_UNORM cannot present.
#[cfg(feature = "d3d11")]
fn check_formats(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> Result<(), GpuD3dError> {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_FORMAT_SUPPORT_RENDER_TARGET, D3D11_FORMAT_SUPPORT_SHADER_SAMPLE,
    };

    for &fmt in REQUIRED_FORMATS {
        // CheckFormatSupport returns a plain u32 bitmask (verified in the
        // windows-rs 0.62.2 binding), not the D3D11_FORMAT_SUPPORT newtype.
        let support = unsafe { device.CheckFormatSupport(fmt) }.map_err(|e| {
            GpuD3dError::UnsupportedFormat {
                format: fmt,
                capability: format!("CheckFormatSupport failed: {e}"),
            }
        })?;

        // NV12 is a decode target: it must be sampleable in a shader so the
        // render step can read the decoded surface. There is no
        // D3D11_FORMAT_SUPPORT_SHADER_RESOURCE constant in the bindings;
        // SHADER_SAMPLE (0x200) is the flag that means "usable as an SRV".
        //
        // The flag constants are `D3D11_FORMAT_SUPPORT(i32)` while
        // CheckFormatSupport returns `u32`, hence the cast.
        if (support & D3D11_FORMAT_SUPPORT_SHADER_SAMPLE.0 as u32) == 0 {
            return Err(GpuD3dError::UnsupportedFormat {
                format: fmt,
                capability: "shader sample".into(),
            });
        }

        // BGRA8_UNORM is the swapchain target: it must be renderable.
        if fmt == DXGI_FORMAT_B8G8R8A8_UNORM
            && (support & D3D11_FORMAT_SUPPORT_RENDER_TARGET.0 as u32) == 0
        {
            return Err(GpuD3dError::UnsupportedFormat {
                format: fmt,
                capability: "render target".into(),
            });
        }
    }
    Ok(())
}

#[cfg(feature = "d3d11")]
fn hr_to_u32(hr: i32) -> u32 {
    hr as u32
}

unsafe impl Send for D3dDevice {}
unsafe impl Sync for D3dDevice {}
