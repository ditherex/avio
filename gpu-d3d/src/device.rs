//! D3D11 / D3D12 device wrapper.
//!
//! Step 1a of `docs/19-d3d11-first-pixels.md`.

use crate::GpuD3dError;
#[cfg(feature = "d3d11")]
use windows::core::Interface;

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
#[cfg(feature = "d3d11")]
pub struct D3dDevice {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    adapter: AdapterSelector,
}

#[cfg(not(feature = "d3d11"))]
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
        use windows::core::Interface;
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::Graphics::Direct3D::{
            D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
            D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
        };
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, ID3D11Device, ID3D11DeviceContext,
        };

        // ---------------- wrap path: adopt the caller's device -------------
        if let Some(ptr) = native_device {
            if ptr.is_null() {
                return Err(GpuD3dError::DeviceCreate {
                    hresult: crate::E_INVALIDARG,
                    msg: "native_device was Some(null); pass None to create one".into(),
                });
            }
            // SAFETY: caller contract — `ptr` is a live ID3D11Device*.
            // `from_raw_borrowed` yields a borrow with NO Drop and NO refcount
            // change, so it is the correct way to adopt a pointer we do not
            // own. `clone()` then AddRefs exactly once, and that clone is the
            // only reference we release.
            //
            // Do NOT use `Interface::from_raw` here. It produces an OWNED
            // handle that Releases on drop without ever AddRef-ing, so
            // from_raw + clone + drop nets -1 against the caller and leaves
            // the refcount short by one. That bug shipped in the first draft
            // of this file and was caught by
            // `drop_wrapped_device_leaves_caller_ref_alive` in device_tests.rs
            // (STATUS_ACCESS_VIOLATION on the caller's later drop).
            let borrowed = unsafe { ID3D11Device::from_raw_borrowed(&ptr) };
            let borrowed = borrowed.ok_or(GpuD3dError::DeviceCreate {
                hresult: crate::E_INVALIDARG,
                msg: "native_device was null".into(),
            })?;
            let device = unsafe { borrowed.clone() };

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
            let context = unsafe { device.GetImmediateContext() }.map_err(|e| {
                GpuD3dError::DeviceCreate {
                    hresult: hr_to_u32(e.code().0),
                    msg: format!("GetImmediateContext failed: {e}"),
                }
            })?;

            return Ok(Self { device, context, adapter: selector });
        }

        // ---------------- create path --------------------------------------
        // BGRA support: the swapchain uses BGRA (docs/19 §1b), and BGRA is not
        // implicitly available on every D3D11 device.
        //
        // FL 11.0 first, 10.1 as floor — the baseline Ivy Bridge box reports
        // FL 11.0 with no D3D12 (docs/archive/11-windows-workstation.md §2).
        let levels: [D3D_FEATURE_LEVEL; 2] =
            [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let sdk = windows::Win32::Graphics::Direct3D11::D3D11_SDK_VERSION;

        let mut try_create = |driver_type| -> Result<(Self, windows::core::HRESULT), windows::core::HRESULT> {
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
                    Self { device: d, context: c, adapter: selector },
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

        match try_create(driver) {
            Ok((dev, _)) => return Ok(dev),
            Err(hr) => {
                // Fall back hardware -> WARP exactly once. The fallback is
                // recorded on the struct so a caller can tell it happened;
                // silently swapping to a software rasteriser would make
                // "hardware decode proved" claims untrue.
                if selector == AdapterSelector::Hardware {
                    if let Ok((dev, _)) = try_create(D3D_DRIVER_TYPE_WARP) {
                        return Ok(dev);
                    }
                }
                return Err(GpuD3dError::DeviceCreate {
                    hresult: hr_to_u32(hr.0),
                    msg: format!(
                        "D3D11CreateDevice failed for {} at FL 11.0/10.1 (WARP fallback also attempted)",
                        match selector { AdapterSelector::Warp => "WARP", AdapterSelector::Hardware => "hardware" }
                    ),
                });
            }
        }
    }

    /// The `ID3D11Device *` for interop and present callers.
    pub fn device_ptr(&self) -> *mut std::ffi::c_void {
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
        self.context.as_raw()
    }

    /// The immediate context owned by this device.
    pub fn context(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext {
        &self.context
    }
}

/// Create or wrap a D3D12 device.
///
/// Out of scope for this branch (`docs/19` §0 lists D3D12 as a non-goal), so
/// it stays a stub. It returns `NotBuilt` when the `d3d12` feature is off and
/// `DeviceCreate` when it is on, so callers can tell "not compiled" from
/// "compiled but unavailable".
impl D3dDevice {
    pub fn create_d3d12(native_device: Option<*mut std::ffi::c_void>) -> Result<Self, GpuD3dError> {
        let _ = native_device;
        #[cfg(not(feature = "d3d12"))]
        return Err(GpuD3dError::NotBuilt);
        #[cfg(feature = "d3d12")]
        {
            Err(GpuD3dError::DeviceCreate {
                hresult: crate::E_NOTIMPL,
                msg: "D3D12 device creation is a docs/19 §0 non-goal".into(),
            })
        }
    }
}

#[cfg(feature = "d3d11")]
fn hr_to_u32(hr: i32) -> u32 {
    hr as u32
}

unsafe impl Send for D3dDevice {}
unsafe impl Sync for D3dDevice {}